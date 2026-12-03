# Spec Delta

## ADDED Requirements

### Requirement: Load reports the attachment state
A `session/load` response for a session bookmarked as remote SHALL carry `_meta.querymt.remoteAttachment` with `state` `attached` or `detached`, the owner's `nodeId`, and its `nodeLabel` when known. A detached state SHALL carry `reason` `owner_unreachable`. It SHALL carry `retryAfterMs` when the agent refuses connects to that session for a cooldown.

#### Scenario: Load of a reachable remote session reports attached
- **GIVEN** a bookmarked remote session whose owner answers
- **WHEN** a client loads it
- **THEN** `_meta.querymt.remoteAttachment.state` is `attached` and `nodeId` is the owner's node id

#### Scenario: Load with the owner unreachable reports detached
- **GIVEN** a bookmarked remote session with a local copy and an owner that does not answer
- **WHEN** a client loads it
- **THEN** `_meta.querymt.remoteAttachment.state` is `detached`, its `reason` is `owner_unreachable`, and `history.stale` is `true`

#### Scenario: Load during a connect cooldown reports when to retry
- **GIVEN** a bookmarked remote session whose last connect failed moments ago
- **WHEN** a client loads it again within the cooldown
- **THEN** `_meta.querymt.remoteAttachment.state` is `detached` and `retryAfterMs` is a positive number of milliseconds

#### Scenario: Local session has no attachment state
- **WHEN** a client loads a session stored on this agent
- **THEN** the response has no `_meta.querymt.remoteAttachment`

### Requirement: Attached load with stale history stays attached
A load whose attachment succeeded but whose history sync with the owner failed SHALL report `state` `attached` together with `history.stale` `true`.

#### Scenario: History sync fails on a working attachment
- **GIVEN** a bookmarked remote session whose attachment is installed, and an owner that fails the history request
- **WHEN** a client loads the session
- **THEN** `_meta.querymt.remoteAttachment.state` is `attached` and `history.stale` is `true`

### Requirement: Detached load carries last-known configuration
A detached load SHALL answer with the mode, reasoning-effort and model configuration options that the local copy's events last recorded for the session. If the local copy does not record all three, the load SHALL answer with no configuration options rather than a partial list or defaults.

#### Scenario: Detached load shows the last model
- **GIVEN** a bookmarked remote session whose local copy recorded mode `plan`, reasoning effort `high` and a model change to `anthropic/claude-sonnet-4` on node `nas`
- **WHEN** a client loads it while the owner is unreachable
- **THEN** `configOptions` holds `mode` `plan`, `reasoning_effort` `high` and `model` `anthropic/claude-sonnet-4` with its node `nas`

#### Scenario: Detached load without recorded configuration
- **GIVEN** a bookmarked remote session whose local copy recorded no configuration change
- **WHEN** a client loads it while the owner is unreachable
- **THEN** `configOptions` is empty

### Requirement: Remote attach reports whether it attached
A `_querymt/remote/attachSession` request for a bookmarked session SHALL report `attached: true` and the owner's configuration options only when an attachment to the owner is installed. When the owner is unreachable and the local copy is served, it SHALL report `attached: false`.

#### Scenario: Attach while the owner is still unreachable
- **GIVEN** a bookmarked remote session with a local copy, whose owner does not answer
- **WHEN** a client sends `_querymt/remote/attachSession` for it
- **THEN** the response has `attached: false`

#### Scenario: Attach after the owner is back
- **GIVEN** a bookmarked remote session that was loaded detached, and an owner that answers again
- **WHEN** a client sends `_querymt/remote/attachSession` for it
- **THEN** the response has `attached: true` and holds the owner's `mode`, `reasoning_effort` and `model` options
