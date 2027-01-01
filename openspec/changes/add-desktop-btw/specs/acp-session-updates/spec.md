# Private side-question delivery

## ADDED Requirements

### Requirement: Private side request

Agents supporting temporary questions SHALL advertise `querymt/session/btw` and `querymt/session/btwCancel`. On stdio and WebSocket, `_querymt/session/btw` takes `session_id`, a client-generated `request_id` and `prompt` (ACP blocks without the prefix). Allow one pending or active question per session, owned by its submitting connection. Acknowledge acceptance, not completion, or reject with a reason before dispatch.

#### Scenario: Accept privately without taking the foreground
- **WHEN** one client asks a valid question while the session's agent is working and a second client observes the session
- **THEN** the caller receives acceptance without waiting for the main run to finish, the other client receives no question or answer, and a competing question in that session is refused while the first is active
- **AND** no prompt, steering input, queued input or foreground state transition is produced by the side request

#### Scenario: Honor the session owner and model
- **WHEN** a client asks through stdio or directly over WebSocket in a session bound to another profile or using a remote inference provider
- **THEN** the owning runtime uses the session's selected model, endpoint and existing permissions without substituting a local default
- **AND** admission requires an accessible open session, a usable selected model and a valid question; apply ordinary image validation and prompt conversion without an extra PDF or text-budget check
- **AND** a mesh attachment to a different session owner is refused without copying that session's context for local inference

### Requirement: Answer from a coherent snapshot

At acceptance the agent SHALL take a read-only snapshot of effective committed history through the last complete step, including the current stored user prompt where applicable. Omit unfinished tool exchanges, incomplete compaction pairs, queued input and uncommitted stream fragments. Do not repair history, fabricate cancelled tool results, trigger compaction or wait for pending tools. Only the side request receives the appended question. Offer and execute no tools.

#### Scenario: Ask during an incomplete exchange
- **WHEN** a question arrives during a streaming reply, a partially returned parallel tool batch or an unfinished compaction
- **THEN** the model receives the latest coherent committed context at acceptance, not a half-exchange, invented result or later commit
- **AND** the main work continues with its own results and no tool repeats or runs on behalf of the question

### Requirement: Stream and cancel independently

Only the submitting connection SHALL receive `_querymt/session/btwUpdate` with `session_id`, `request_id` and `kind`. A `delta` carries visible `text`. While connected, each accepted request ends with exactly one `done`, `failed` (with a safe `message`) or `cancelled`. `_querymt/session/btwCancel` with both IDs SHALL stop only the matching caller's side work. Disconnect and session teardown release that work.

#### Scenario: Deliver visible text in order
- **WHEN** a streaming provider returns multiple text chunks, or a non-streaming provider returns a complete answer
- **THEN** the caller receives ordered visible deltas as available or one complete text delta, followed by completion; provider failure after acceptance terminates the exchange without falling back to chat
- **AND** a refusal conveys the provider's reason in the failure message; thinking, tool arguments and ordinary assistant updates are not answer text and are not emitted for this request

#### Scenario: Cancel only the matching question
- **WHEN** the user dismisses a streaming answer, explicitly reloads the session or loses the connection
- **THEN** the side request stops and its slot becomes reusable without cancelling the main run

### Requirement: No conversation residue

Neither question, attachments nor answer SHALL become chat history, durable session events, command or prompt records, replay or input to subsequent model requests, including by provider continuation. Accounting retains usage metadata only. The optional developer traffic log remains unchanged. Explicit user copying or resubmission is a separate action.

#### Scenario: Reload and continue without side content
- **WHEN** the agent finishes a side answer, the main run continues and the session is later resumed or reloaded and prompted again
- **THEN** neither side marker nor attachment appears in the subsequent provider requests, history pages, replay, snapshots, title requests or summary requests
- **AND** only the ordinary conversation resumes, with the incurred usage still counted
