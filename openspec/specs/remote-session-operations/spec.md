# remote-session-operations Specification

## Purpose

Defines how operations on a session hosted on another mesh node reach that owner, including when no attachment to it is installed on the attaching agent, and how an operation on an unknown session is reported.

## Requirements

### Requirement: Operations on a remote session reach its owner
An operation on a session bookmarked as hosted on another node SHALL be carried out by that owner. These operations are prompt, cancel, input submission, queued-input discard, model, mode, reasoning-effort and LLM-parameter changes, undo, redo, and steer and queue through the agent API. If no attachment to the session is installed, the agent SHALL connect to the owner first and then carry out the operation.

#### Scenario: Model change on a session opened while its owner was unreachable
- **GIVEN** a bookmarked remote session that was loaded from the local copy because its owner did not answer, so no attachment is installed
- **WHEN** the owner is reachable again and a client sends `session/set_config_option` with `configId` `model`
- **THEN** the agent connects to the owner, the owner's session uses the selected model, and the request succeeds

#### Scenario: Model selection through session/set_model on an unattached session
- **GIVEN** a bookmarked remote session with no attachment installed
- **WHEN** a client sends `session/set_model` for it
- **THEN** the agent connects to the owner and the owner's session uses the selected model

#### Scenario: Reasoning effort change on an unattached session
- **GIVEN** a bookmarked remote session with no attachment installed
- **WHEN** a client sends `session/set_config_option` with `configId` `reasoning_effort` and value `high`
- **THEN** the owner's session has reasoning effort `high`, and the response's `reasoning_effort` option has current value `high`

#### Scenario: LLM parameters on an unattached session
- **GIVEN** a bookmarked remote session with no attachment installed
- **WHEN** the agent API sets the session's LLM parameters
- **THEN** the owner's session uses those parameters

#### Scenario: Undo on an unattached session
- **GIVEN** a bookmarked remote session with no attachment installed
- **WHEN** a client sends `_querymt/session/undo` for it
- **THEN** the undo is carried out by the owner, and an undo the owner refuses reports the owner's reason rather than "Session not found"

#### Scenario: Redo on an unattached session
- **GIVEN** a bookmarked remote session with no attachment installed
- **WHEN** a client sends `_querymt/session/redo` for it
- **THEN** the redo is carried out by the owner, and a redo the owner refuses reports the owner's reason rather than "Session not found"

#### Scenario: Steering through the agent API on an unattached session
- **GIVEN** a bookmarked remote session with no attachment installed and a run in progress on the owner
- **WHEN** the agent API steers or queues a prompt for the session
- **THEN** the owner receives the input

### Requirement: Owner unreachable during an operation
When the agent cannot connect to a remote session's owner for an operation within the operation's connect budget, the operation SHALL fail with the typed remote-connect error. A connect attempt refused because of a recent failure SHALL report when it may be retried. The operation SHALL NOT be carried out on the local copy. A cancel is the exception: when the connect error is retryable, the cancel SHALL succeed without effect; a connect error that is not retryable SHALL still be reported.

#### Scenario: Owner still offline when the model is changed
- **GIVEN** a bookmarked remote session with no attachment installed and an owner that does not answer
- **WHEN** a client changes the session's model
- **THEN** the request fails with a remote-connect error marked retryable, and the local copy's model is unchanged

#### Scenario: Cancel while the owner is offline
- **GIVEN** a bookmarked remote session with no attachment installed and an owner that does not answer
- **WHEN** a client cancels the session
- **THEN** the cancel succeeds without effect

### Requirement: Configuration change answers with the owner's state
A successful `session/set_config_option` for `model`, `mode` or `reasoning_effort` SHALL answer with the configuration options of the session's state after the change, as reported by the session's owner. The agent SHALL NOT need a separate read of the session's state to answer.

#### Scenario: Mode change answer reflects the owner
- **GIVEN** a remote session whose owner has reasoning effort `high`
- **WHEN** a client sets the mode to `review` through `session/set_config_option`
- **THEN** the response's `mode` option has current value `review`, its `reasoning_effort` option has current value `high`, and it includes a `model` option

### Requirement: Unknown session reported the same in every build
An operation, configuration change, undo or redo on a session that is neither stored locally nor bookmarked SHALL fail with JSON-RPC error code `-32602` and error data `code` `session_not_found` naming the session, whether or not the agent was built with mesh support.

#### Scenario: Configuration change for an unknown session
- **WHEN** a client sends `session/set_config_option` for a session id the agent does not know
- **THEN** the request fails with code `-32602` and error data `code` `session_not_found`

#### Scenario: Prompt for an unknown session without mesh support
- **GIVEN** an agent built without mesh support
- **WHEN** a client prompts a session id the agent does not know
- **THEN** the request fails with code `-32602` and error data `code` `session_not_found`

#### Scenario: Cancel for an unknown session is accepted
- **WHEN** a client cancels a session id the agent does not know
- **THEN** the cancel succeeds without effect

### Requirement: Stored local session that is not loaded
An operation on a session stored on this agent that has no live session actor SHALL fail with JSON-RPC error code `-32602` and the message "unknown session", not an internal error, whether or not the agent was built with mesh support. A cancel for such a session SHALL succeed without effect. A cancel for a session whose binding to a profile runtime or delegate cannot be resolved SHALL fail with the binding's error.

#### Scenario: Mode change for a stored session that is not loaded
- **GIVEN** a session stored on this agent that has not been loaded since the agent started
- **WHEN** a client changes its mode through `session/set_config_option`
- **THEN** the request fails with code `-32602` and the message "unknown session"

#### Scenario: Cancel for a stored session that is not loaded
- **GIVEN** a session stored on this agent that has not been loaded since the agent started
- **WHEN** a client cancels it
- **THEN** the cancel succeeds without effect

### Requirement: Owner lookup leaves time to resume
When connecting to a remote session whose bookmark names its owner, the agent's search of the mesh directory SHALL use at most one third of the connect budget. When that share is used up, the agent SHALL ask the owner's node to resume the session directly within the remaining budget.

#### Scenario: Slow directory lookup on open
- **GIVEN** a bookmarked remote session whose owner serves it, and a mesh directory lookup that does not finish within one third of the open budget
- **WHEN** the session is opened
- **THEN** the agent resumes the session through the owner's node and the load is attached, not served from the local copy

### Requirement: Serving the local copy is logged
When a load of a remote session is answered from the local copy because the owner was unreachable, the agent SHALL log a warning naming the session, the owner node and the connect error.

#### Scenario: Owner unreachable on open
- **GIVEN** a bookmarked remote session with a local copy and an owner that does not answer
- **WHEN** the session is loaded
- **THEN** the load succeeds from the local copy and a warning names the session, the node and the connect error
