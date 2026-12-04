## ADDED Requirements

### Requirement: Parallel delegation slots are per parent session
At most `max_parallel` delegations requested by one parent session SHALL execute at once; further delegations of that session SHALL wait, in the order they request a slot, until one of its running delegations ends. Delegations of different parent sessions SHALL NOT wait for each other, whichever profile or runtime they share. A delegated session that delegates SHALL count as its own parent session.

#### Scenario: Delegations of different sessions run at the same time
- **WHEN** `max_parallel = 1` and two sessions of the same runtime each request one delegation while the other's delegation is running
- **THEN** both delegations create their child sessions and execute at the same time

#### Scenario: A session's second delegation waits for its first
- **WHEN** `max_parallel = 1` and one session requests two delegations
- **THEN** the second delegation creates its child session only after the first delegation has ended

#### Scenario: A waiting session is not held up by another session's delegations
- **WHEN** `max_parallel = 1`, session A has one running delegation and one waiting, and session B then requests a delegation
- **THEN** session B's delegation starts without waiting for either of session A's delegations

### Requirement: Delegate tool calls report a delegation that has no child yet
WHEN the parent's client advertised `subagents`, a delegate tool call whose delegation has no child session SHALL get a `tool_call_update` carrying only `_meta.querymt.delegation` with `delegationId` and `stage` (`queued` while it waits for a slot, `executing` once it holds one), on accept and on each stage change, until the child is announced. It SHALL NOT change the tool call's status or content.

#### Scenario: Queued delegation is reported on its tool call
- **WHEN** `max_parallel = 1`, a session's first delegation is running, and the agent calls the delegate tool again with tool call id `t2`
- **THEN** the client receives a `tool_call_update` for `t2` whose `_meta.querymt.delegation` has that delegation's id and `stage` `queued`

#### Scenario: Slot acquired is reported before the child exists
- **WHEN** the queued delegation of tool call `t2` gets a slot
- **THEN** the client receives a `tool_call_update` for `t2` with `_meta.querymt.delegation.stage` `executing`, before the `subagent_update` announcing its child

#### Scenario: Client without the subagents capability gets no delegation stage
- **WHEN** the parent's client omits `subagents` and a delegation waits for a slot
- **THEN** no `tool_call_update` it receives carries `_meta.querymt.delegation`

### Requirement: Delegate tool calls report a delegation that ended without a child
WHEN a delegation whose pre-child stage was sent to a client ends without a child (it fails, is cancelled, also while it waits for a slot, or cancel is requested before its child exists), that client SHALL receive one last `tool_call_update` for the delegate tool call whose `_meta.querymt.delegation` has the `delegationId` and `stage` `null`, without status or content. No later update for that tool call SHALL carry a stage.

#### Scenario: Delegation cancelled while queued clears its stage
- **WHEN** the queued delegation of tool call `t2` is cancelled before it gets a slot
- **THEN** the client receives a `tool_call_update` for `t2` whose `_meta.querymt.delegation.stage` is `null`, with no status or content
- **AND** no later `tool_call_update` for `t2` carries a delegation stage

#### Scenario: Delegation that fails before its child clears its stage
- **WHEN** the delegation of tool call `t2` has stage `executing` and fails before it creates a child session
- **THEN** the client receives a `tool_call_update` for `t2` whose `_meta.querymt.delegation.stage` is `null`

### Requirement: Load snapshots report delegations that have no child yet
Load snapshots SHALL carry `delegateToolCallUpdates`: for every delegation of the session that has a delegate tool call, no child session and has not ended, the latest `tool_call_update` described by "Delegate tool calls report a delegation that has no child yet", including the live stage of delegations waiting or starting at load time. The list SHALL be empty when there is none.

#### Scenario: Snapshot shows a queued delegation
- **WHEN** a client loads a session while one of its delegations, requested by tool call `t2`, waits for a slot
- **THEN** the load snapshot's `delegateToolCallUpdates` holds a `tool_call_update` for `t2` with `_meta.querymt.delegation.stage` `queued`

#### Scenario: Snapshot omits a delegation that ended without a child
- **WHEN** a client loads a session whose delegation of tool call `t2` was cancelled while it waited for a slot
- **THEN** `delegateToolCallUpdates` holds no update for `t2`

#### Scenario: Snapshot omits delegations that have a child
- **WHEN** a client loads a session whose only delegation has created its child session
- **THEN** `delegateToolCallUpdates` is empty and `subagentUpdates` holds the child

### Requirement: The child reference reaches a delegate tool call whose id is known late
The `session` content referencing a delegation's child SHALL be sent on the delegate tool call once both the child is announced and the tool call id is known, in whichever order those become known, exactly once per connection.

#### Scenario: Child announced before the tool call id is known
- **WHEN** a delegation's child is announced by a delegation event that carries no tool call id, and a later event of the same delegation carries tool call id `t1`
- **THEN** the client receives a `tool_call_update` for `t1` with `session` content referencing the child, once
