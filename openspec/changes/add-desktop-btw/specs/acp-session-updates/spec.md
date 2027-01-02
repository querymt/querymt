# Private side-question delivery

## ADDED Requirements

### Requirement: Private side request

Agents SHALL advertise supported `querymt/session/btw` and `querymt/session/btwCancel` methods. Each session allows one pending or active question, owned by its submitting connection.

ACP's draft `session/fork` is closest: it uses the conversation without extending the original history. A fork is a full, persisted, listed session with tools, not a private temporary answer that cannot execute tools.

#### Scenario: Accept privately without taking the foreground
- **WHEN** one client asks a valid question over stdio or WebSocket via `_querymt/session/btw` with `sessionId`, a client-generated `requestId` and `prompt` (ACP blocks without the prefix), while the agent is working and another client observes the session
- **THEN** the caller receives acceptance without waiting for the main run to finish, the other client receives no question or answer, and a competing question in that session is refused with a reason before dispatch while the first is pending or active
- **AND** no prompt, steering input, queued input or foreground state transition is produced by the side request

#### Scenario: Honor the session owner and model
- **WHEN** a client asks through stdio or directly over WebSocket in a session bound to another profile or using a remote inference provider
- **THEN** the owning runtime uses the session's selected model, endpoint and existing permissions without substituting a local default
- **AND** admission requires an accessible open session, a usable selected model and a valid question; apply ordinary image validation and prompt conversion without an extra PDF or text-budget check
- **AND** a mesh attachment to a different session owner is refused without copying that session's context for local inference

### Requirement: Answer from a coherent snapshot

At acceptance the agent SHALL take a read-only snapshot of effective committed history through the last complete step, including the current stored user prompt where applicable. Omit unfinished tool exchanges, incomplete compaction pairs, queued input and uncommitted stream fragments. Do not repair history, fabricate cancelled tool results, trigger compaction or wait for pending tools. Only the side request receives the appended reminder and question.

#### Scenario: Reuse the main request's schemas and cache hints
- **WHEN** preparing a side request
- **THEN** reuse the remembered leading schemas and project stored tool changes only if the remembered request used them and the current provider supports them
- **AND** before a leading list is remembered, project without native signed thinking, tool changes or tools
- **AND** mark only eligible history messages as for the main request, never the appended reminder or question

#### Scenario: Ignore a side tool call
- **WHEN** the side response contains a tool call
- **THEN** the agent never executes it and keeps only visible answer text, or reports a brief explanation if there is none

#### Scenario: Ask during an incomplete exchange
- **WHEN** a question arrives during a streaming reply, a partially returned parallel tool batch or an unfinished compaction
- **THEN** the model receives the latest coherent committed context at acceptance, not a half-exchange, invented result or later commit
- **AND** the main work continues with its own results and no tool repeats or runs on behalf of the question

### Requirement: Stream and cancel independently

Only the submitting connection SHALL receive `_querymt/session/btwUpdate` with `sessionId`, `requestId` and `update`. While connected, each accepted request ends with exactly one idle state update. `_querymt/session/btwCancel` with both IDs SHALL stop only the matching caller's side work. Disconnect and session teardown release that work.

#### Scenario: Deliver visible text in order
- **WHEN** a streaming provider returns multiple text chunks, or a non-streaming provider returns a complete answer
- **THEN** the caller receives ordered visible deltas as available or one complete text delta, followed by completion; provider failure after acceptance terminates the exchange without falling back to chat
- **AND** following the ACP v2 shape, each `agent_message_chunk` carries visible text in an ACP content block and an opaque `messageId` shared by all chunks of the answer and unique within the session; thinking, tool arguments and ordinary assistant updates are not emitted
- **AND** the terminal `state_update` uses `state: idle` and a `stopReason` of `end_turn`, `cancelled`, `max_tokens`, `refusal` or `error`; only `error` carries a sibling `error` object with an integer `code` and a `message`

#### Scenario: Cancel only the matching question
- **WHEN** the user dismisses a streaming answer, explicitly reloads the session or loses the connection
- **THEN** the side request stops and its slot becomes reusable without cancelling the main run

### Requirement: No conversation residue

Neither question, attachments nor answer SHALL become chat history, durable session events, command or prompt records, replay or input to subsequent model requests, including by provider continuation. Accounting retains usage metadata only. The optional developer traffic log remains unchanged. Explicit user copying or resubmission is a separate action.

#### Scenario: Reload and continue without side content
- **WHEN** the agent finishes a side answer, the main run continues and the session is later resumed or reloaded and prompted again
- **THEN** neither side marker nor attachment appears in the subsequent provider requests, history pages, replay, snapshots, title requests or summary requests
- **AND** only the ordinary conversation resumes, with the incurred usage still counted
