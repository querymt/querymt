# agent-delegation Specification

## Purpose

Defines what happens after an agent delegates a task: the request always runs or fails, and the delegated session's activity and questions reach the user, for local and remote members alike.

## Requirements

### Requirement: A delegation request always runs or fails
In every runtime, whatever configuration created it, an accepted delegation request SHALL be executed on the target member. A request that cannot be executed SHALL fail with an error returned to the delegating agent. A delegation SHALL NOT remain in the requested state without anything executing it.

#### Scenario: Delegation from a plain agent runs
- **WHEN** a runtime built from an `[agent]` configuration has one member and its root agent delegates a task to that member
- **THEN** a session is created for the member and runs the task
- **AND** the delegation is recorded as complete and the root agent receives the result

#### Scenario: Protocol target that cannot be built fails the delegation
- **WHEN** the root agent delegates to a protocol delegation target whose runtime fails to build on first use
- **THEN** the delegation fails with an error naming the target and the cause
- **AND** a later delegation to the same target attempts the build again

### Requirement: Delegation is enabled when the root agent may call the delegate tool
Delegation SHALL be enabled for a runtime exactly when its root agent may call the `delegate` tool: its `tools` list is empty or selects `delegate`, and delegation was not turned off with the deprecated `[quorum] delegation = false`. WHEN delegation is enabled, the root agent SHALL be offered the `delegate` tool. WHEN it is disabled, the root agent SHALL NOT be offered it. Member agents SHALL never be offered the `delegate` tool.

#### Scenario: Unrestricted agent can delegate
- **WHEN** an `[agent]` configuration sets no `tools` restriction and the runtime has a member
- **THEN** the root agent's tool list contains `delegate`
- **AND** a delegation to that member runs

#### Scenario: Agent whose tools exclude delegate cannot delegate
- **WHEN** an `[agent]` configuration sets `tools = ["read_tool"]` and defines one delegate
- **THEN** the root agent's tool list does not contain `delegate`
- **AND** `querymt/agents/list` still lists the configured delegate

#### Scenario: Member agents are not offered the delegate tool
- **WHEN** a configured delegate with no `tools` restriction runs a delegated session
- **THEN** that session's tool list does not contain `delegate`

### Requirement: Delegated activity is visible to the delegator's client
Live events of a delegated session SHALL be delivered to the client that owns the parent session, for every member: configured, protocol, added at runtime, or remote. Delivery SHALL NOT depend on when the member was added or first built relative to when the client connected.

#### Scenario: Protocol target activity reaches the parent's client
- **WHEN** a client owns a session whose root agent delegates to a protocol delegation target
- **THEN** the client receives the delegated session's tool and message events

#### Scenario: Activity of a member added after connect reaches the client
- **WHEN** a client connects, a member is then added, and the root agent delegates to it
- **THEN** the client receives the delegated session's events without reconnecting

#### Scenario: Remote member activity reaches the parent's client
- **WHEN** the root agent delegates to a member hosted on another mesh node
- **THEN** the client that owns the parent session receives the delegated session's events

### Requirement: Interactions raised in delegated sessions reach the user
An approval, permission request or question raised in a delegated session SHALL be delivered to the client that owns the parent session, and the user's answer SHALL resume the delegated turn. No kind of member SHALL fail or skip an interaction only because its session is delegated.

#### Scenario: Protocol target skill approval reaches the user
- **WHEN** a protocol delegation target attached to MCP server `docs` loads skill `docs.guide` and no skill permission pattern matches it
- **THEN** the approval request, offering `Allow`, `Allow for this session` and `Deny`, is delivered to the client that owns the parent session
- **AND** after the user answers `Allow`, the skill loads and the delegated turn continues

#### Scenario: Protocol target tool permission request reaches the user
- **WHEN** a protocol delegation target calls a tool whose permission is `ask`
- **THEN** the permission request is delivered to the client that owns the parent session
- **AND** the user's decision is applied to that tool call

#### Scenario: Remote member interaction reaches the user
- **WHEN** a session delegated to a member on another mesh node raises a permission request
- **THEN** the request is delivered to the client that owns the parent session
- **AND** the user's answer resumes the remote turn

### Requirement: A delegation runs in the runtime that requested it
WHEN several runtimes share one event stream, as profile runtimes do, a delegation request SHALL be executed only by the runtime that owns the requesting session, using that runtime's roster.

#### Scenario: Two profiles delegate at the same time
- **WHEN** profile `a` with member `coder` and profile `b` with member `writer` each have a session that delegates at the same time
- **THEN** the first delegation runs on `coder` and the second on `writer`
- **AND** neither fails with an unknown-agent error

### Requirement: Remote members do not depend on their peer being reachable at startup
A configured remote member SHALL be added to the roster whether or not its peer is reachable when the runtime starts. Delegating to a member whose peer is unreachable SHALL fail with an error naming the peer. Delegating SHALL succeed once the peer is reachable, without a restart.

#### Scenario: Remote member is listed while its peer is unreachable
- **WHEN** a runtime starts with remote agent `gpu` on peer `gpu-node` and that peer is not reachable
- **THEN** `querymt/agents/list` contains `gpu`
- **AND** delegating to `gpu` fails with an error naming `gpu-node`

#### Scenario: Delegation succeeds once the peer appears
- **WHEN** the peer of a listed remote member becomes reachable after the runtime started
- **THEN** the next delegation to that member creates a session on the peer and completes

### Requirement: The planning brief reuses a current compaction summary
When a planning summary is configured and the delegating session's latest compaction summary is followed only by notices, tool records, and the assistant message that calls `delegate`, the delegate's planning brief SHALL be that summary, and no summary request SHALL be sent. Otherwise the brief SHALL be produced as before.

#### Scenario: Delegation right after the delegator compacted
- **WHEN** the delegating session was compacted, then stored a continuation notice and a tool baseline, and its next reply calls `delegate`
- **THEN** the delegate's planning brief is the compaction summary, no summary request is sent and no summary cost is recorded

#### Scenario: Delegator worked after its compaction
- **WHEN** the delegating session received tool results after its latest compaction and then calls `delegate`
- **THEN** the planning brief is produced from its history as before

### Requirement: A stalled delegate is cancelled by an activity watchdog
While a delegate runs a delegation's prompt, the runtime SHALL cancel the delegation when the delegate session has emitted no event for `wait_timeout_secs`. Every event of the delegate session, including streamed output and tool progress, SHALL restart the clock. A delegate that keeps emitting events SHALL never be cancelled by the watchdog. With `wait_timeout_secs = 0` the watchdog SHALL NOT cancel. The watchdog SHALL send nothing to any model and SHALL add nothing to any session's history.

#### Scenario: Busy delegate outlives the limit
- **WHEN** `wait_timeout_secs = 2` and a delegate emits model output or tool events at least once a second for 10 seconds
- **THEN** the delegation is not cancelled and completes with the delegate's result

#### Scenario: Tool progress keeps a long call alive
- **WHEN** `wait_timeout_secs = 2` and an open tool call reports progress every second for 6 seconds
- **THEN** the delegation is not cancelled

#### Scenario: Silent delegate is cancelled
- **WHEN** `wait_timeout_secs = 2` and a delegate with no pending user question emits no event for 2 seconds
- **THEN** the delegation is cancelled, its status is `cancelled` and its worktree, if isolated, is kept

#### Scenario: Silent long tool call is cancelled
- **WHEN** `wait_timeout_secs = 2` and the delegate's tool call runs for 5 seconds without emitting an event
- **THEN** the delegation is cancelled when the tool call has been silent for 2 seconds

#### Scenario: Watchdog turned off
- **WHEN** `wait_timeout_secs = 0` and a delegate emits no event for 10 seconds
- **THEN** the delegation is not cancelled by the watchdog

#### Scenario: Watchdog adds nothing to model context
- **WHEN** a delegate runs for 10 times the limit without being cancelled and then completes
- **THEN** the delegating session's history contains only the delegation's completion message and no watchdog message
- **AND** no model request is made for the watchdog

### Requirement: Waiting for the user pauses the watchdog
While a permission request or question raised in the delegate session is unanswered, the watchdog SHALL NOT cancel the delegation. The silence clock SHALL restart with the delegate session's next event.

#### Scenario: Unanswered permission request
- **WHEN** `wait_timeout_secs = 2` and the delegate's permission request stays unanswered for 10 seconds
- **THEN** the delegation is not cancelled
- **AND** after the user answers, the delegate is cancelled only if it then stays silent for 2 seconds

#### Scenario: Unanswered question
- **WHEN** `wait_timeout_secs = 2` and a question asked by the delegate stays unanswered for 10 seconds
- **THEN** the delegation is not cancelled

### Requirement: Each delegation has its own watchdog clock
Each delegation's watchdog SHALL start when the prompt is handed to its delegate. Time the delegation spends requested, queued for a parallel slot or being prepared SHALL NOT count. Cancelling one stalled delegation SHALL NOT cancel or shorten the time of any other delegation.

#### Scenario: Queued delegation is not charged for its queue time
- **WHEN** `max_parallel = 1`, `wait_timeout_secs = 2` and a second delegation waits 5 seconds in the queue while the first runs and stays active
- **THEN** the second delegation is not cancelled when it starts and gets its own 2-second silence limit

#### Scenario: One stalled delegation in a batch
- **WHEN** two delegations run in parallel, one goes silent past `wait_timeout_secs` and the other keeps emitting events
- **THEN** only the silent delegation is cancelled and the other completes normally

### Requirement: The watchdog applies under both wait policies
The watchdog SHALL apply to every running delegation whatever the `wait_policy` and whether or not the delegating agent is currently waiting for it. The delegating agent's wait SHALL have no timer of its own; it SHALL end on delegation outcomes, steering or cancellation only.

#### Scenario: Stalled delegate under wait policy any
- **WHEN** `wait_policy = "any"`, `wait_timeout_secs = 2` and the only pending delegate goes silent
- **THEN** the delegation is cancelled after 2 seconds and the delegating agent resumes with the cancellation outcome

#### Scenario: Stalled delegate that is not being waited for
- **WHEN** a delegation was suspended because the user steered the delegating agent, and its delegate then goes silent past `wait_timeout_secs`
- **THEN** the delegation is cancelled and the outcome is reported to the delegating agent at its next reconciliation

#### Scenario: Waiting does not cancel an active delegate
- **WHEN** `wait_policy = "all"`, `wait_timeout_secs = 2` and a single delegate stays active for 10 seconds while the delegating agent waits
- **THEN** the wait does not end before the delegate finishes

### Requirement: A watchdog cancellation states why
A delegation cancelled by the watchdog SHALL be reported with a reason that names `wait_timeout_secs`, its value in seconds and the delegate's last event kind and how long ago it was. The `delegation_cancelled` event SHALL carry the reason in an optional `reason` field, omitted for cancellations without one, and the delegating agent's outcome message SHALL contain it. No message SHALL describe an active delegate as inactive. A cancellation of an isolated delegation SHALL also state what became of its worktree (see "A cancelled or failed isolated delegation states what became of its worktree").

#### Scenario: Reason names the limit and the last event
- **WHEN** a delegate's last event was `tool_call_start` and it then stayed silent past `wait_timeout_secs = 600`
- **THEN** the `delegation_cancelled` event has a `reason` containing `wait_timeout_secs`, `600` and `tool_call_start`
- **AND** the delegating agent's outcome message contains the same reason

#### Scenario: User cancellation has no reason
- **WHEN** the user cancels a delegation that runs in a shared checkout
- **THEN** the `delegation_cancelled` event has no `reason` field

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

### Requirement: A cancelled or failed isolated delegation states what became of its worktree
The reason of a `delegation_cancelled` event of an isolated delegation, and the failure message of a failed one, SHALL say what became of the delegate's worktree. A retained worktree SHALL be named together with the delegation id that created it, as the value to pass as `handoff_from` to continue in it. A worktree the delegate never changed SHALL be removed when the delegation is cancelled, and the reason SHALL say that it was removed and that a retry starts from a new worktree. A worktree taken over by `handoff_from` SHALL NOT be removed by a cancellation. A removal that is refused or cannot be completed SHALL leave the worktree retained and be reported as retained.

The statement SHALL describe the worktree as it stands when the delegation is reported, not as it was when the delegation began. `handoff_from` SHALL be offered only for a worktree that is `Ready` and has an owner session; any other worktree (without an owner, failed, archived, still being provisioned or removed, or still being taken over by a session that had not finished starting, in which case its current owner SHALL be named) SHALL be reported with its workspace id and why it cannot be continued by `handoff_from`. A worktree whose record cannot be read when the delegation is reported SHALL be reported as of unknown state; the state it had when the delegation began SHALL NOT be reported in its place.

An unchanged worktree is one that exists, is checked out at its recorded baseline commit and has no uncommitted, untracked or ignored file. A worktree whose baseline or branch tip cannot be read is not unchanged. A cancellation SHALL remove only a worktree owned by the cancelled attempt's own session (or by no session), SHALL check that again once the owner is stopped and before anything changes, and every wait of the removal SHALL end `cancel_grace_secs` after the delegation's terminal step began (the time spent stopping the delegate is not granted again); a removal that has started SHALL be finished.

#### Scenario: A worktree that can no longer be continued says so
- **WHEN** a delegation fails after its worktree was failed or archived
- **THEN** the failure message names the workspace id, says it cannot be continued by `handoff_from`, and does not offer `handoff_from`

#### Scenario: Retained worktree names the id to continue with
- **WHEN** an isolated coder that has written a file is cancelled
- **THEN** its worktree is kept and the `reason` contains `handoff_from` and the id of the delegation that created the worktree

#### Scenario: Unchanged worktree is removed
- **WHEN** an isolated coder that has changed nothing is cancelled
- **THEN** its worktree no longer exists and its record is `removed`
- **AND** the `reason` says the worktree had no changes and was removed, and does not offer `handoff_from`

#### Scenario: Handed-over worktree is kept
- **WHEN** a delegate that took over a worktree by `handoff_from` and changed nothing is cancelled
- **THEN** the worktree is kept

#### Scenario: User cancellation of an isolated delegation reports its worktree
- **WHEN** the user cancels an isolated delegation
- **THEN** the `reason` states what became of its worktree and names no watchdog limit

### Requirement: A delegate's session is created independently of a cancellation
The session of an isolated delegate moves ownership of its worktree to it (by handoff or by binding). A cancellation that cuts the delegation off while the session is being created SHALL NOT interrupt that step: it SHALL end with the session created and recorded as the delegation's child, or failed, and the cancelled delegation's report SHALL wait for it (at most the terminal step limit). When it does not settle in time the report SHALL say that the worktree was still being taken over, and no worktree SHALL be removed; once the creation ends, a session it made SHALL be stopped and resolved. The delegate's checkout SHALL be held from the moment its session exists, before the creating step can wait on anything else.

#### Scenario: Cut off while the successor is being created
- **WHEN** a delegation by `handoff_from` is cancelled and cut off while its session is being created
- **THEN** the session creation runs to its end, the child session is stopped and resolved by the terminal step, the transfer is recorded on the previous owner's stream, and `delegation_cancelled` is published
- **AND** the worktree can be handed on again by `handoff_from`

### Requirement: A cancelled delegation is always reported
A delegation that is cancelled after it was claimed SHALL end with status `cancelled` and exactly one `delegation_cancelled` event, unless it reached another terminal status first. This SHALL hold whatever the delegation was doing when it was cancelled (waiting for a slot, setting up, running its prompt or verifying), and when it does not stop within `cancel_grace_secs`: such a delegation SHALL be cut off and then reported. Its delegation activity SHALL end only after the terminal event.

#### Scenario: Cancelled while queued
- **WHEN** a delegation waiting for a free slot is cancelled
- **THEN** it never starts, its status is `cancelled` and `delegation_cancelled` is published

#### Scenario: Cancelled during a step that ignores the cancellation
- **WHEN** a delegation whose verification keeps running is cancelled with `cancel_grace_secs = 1`
- **THEN** within a few seconds its status is `cancelled`, its child session is resolved and `delegation_cancelled` is published before its activity ends

### Requirement: Delegations left running by an exited process are closed
Before a local parent session's actor accepts input, and before its load snapshot is served, each of its delegations that is `requested` or `running` and that no live process runs SHALL end with status `failed` and exactly one `delegation_failed` event. Which delegations a live process runs is set by the next requirement. The failure reason SHALL say that the process running the delegation exited.

#### Scenario: Running delegation of an exited process
- **WHEN** a parent session is loaded whose delegation D is recorded `running`, no live process holds D's delegation lease, its child session's run lease is free, and this process does not execute D
- **THEN** D ends `failed` with one `delegation_failed` event whose reason says the process running the delegation exited

#### Scenario: Retained worktree is named on closure
- **WHEN** the closed delegation ran in an isolated worktree that is retained with edits
- **THEN** the failure reason also names the worktree and the `handoff_from` id to continue it, as for any failed isolated delegation

#### Scenario: Closing is idempotent
- **WHEN** two processes load the same parent session after its delegation's process exited
- **THEN** the delegation ends `failed` once, with exactly one `delegation_failed` event

#### Scenario: Remote parent is not reconciled
- **WHEN** the parent session is hosted on a remote node
- **THEN** its delegations are not closed by the loading process

#### Scenario: Event of an earlier version without its status
- **WHEN** a delegation is `running`, its journal already holds its `delegation_failed` event, and no live process runs it
- **THEN** the next load ends the delegation `failed` and records no second event

#### Scenario: Child session is resolved
- **WHEN** a delegation with a child session on this node is closed
- **THEN** the child session is marked resolved

#### Scenario: Reopened child stays open
- **WHEN** the user reopens the child session of a closed delegation and the parent session is loaded again
- **THEN** the child session stays open

#### Scenario: Child reopened before its resolution arrives
- **WHEN** a load closes a delegation and the user reopens its child session before the child's owner applies the resolution
- **THEN** the child session stays open

### Requirement: An ended delegation has its terminal event
The final status of a delegation of a local parent session and the terminal event that matches it SHALL be recorded in one transaction: neither SHALL exist without the other, also when the process exits or shuts down meanwhile. Only the path that ends the delegation SHALL report it. Delegations that earlier versions ended without an event SHALL get it once, when the session database is upgraded.

#### Scenario: Shutdown cuts off a delegation
- **WHEN** the agent shuts down and a delegation does not stop within the shutdown grace
- **THEN** its status is `cancelled` and one `delegation_cancelled` event is recorded

#### Scenario: Shutdown while a finished delegation is being settled
- **WHEN** a delegation completed and the agent shuts down before its child session is resolved
- **THEN** its status is `complete`, its `delegation_completed` event holds the delegate's summary, and the child session is resolved

#### Scenario: Event that cannot be written
- **WHEN** the terminal event of a `running` delegation cannot be written
- **THEN** the delegation stays `running`

#### Scenario: Ended by an earlier version without an event
- **WHEN** a session database is upgraded that holds a `cancelled` delegation whose journal requested it and has no terminal event
- **THEN** the journal holds exactly one `delegation_cancelled` event for it

### Requirement: Delegations run by a live process are left open
A `requested` or `running` delegation that a live process runs SHALL keep its status, and no event SHALL be recorded for it when its parent session is loaded. A delegation counts as run when this process executes it; when a live process holds its delegation lease (held by the process that executes it from accepting the request until its final status is recorded); or when the run lease of its child session or of its parent session is held.

#### Scenario: Delegation running in another process is left alone
- **WHEN** the child session of a `running` delegation holds its run lease in another live process
- **THEN** the delegation stays `running` and no event is recorded

#### Scenario: Delegation lease held by another process
- **WHEN** a `running` delegation's lease is held by another live process and its child session's run lease is free
- **THEN** the delegation stays `running` and no event is recorded

#### Scenario: Requested delegation of a live parent run is left alone
- **WHEN** a parent session is loaded while a live process holds its run lease and its delegation D is `requested`
- **THEN** D stays `requested` and no event is recorded

#### Scenario: Delegation lease cannot be taken
- **WHEN** the process that would execute a `requested` delegation repeatedly fails to take its delegation lease with an I/O error
- **THEN** the delegation ends `failed` with that error and its delegate never starts

#### Scenario: Running delegation without a lease of its own
- **WHEN** a parent session is loaded while a live process holds its run lease, and its `running` delegation D has a free delegation lease and no recorded child session
- **THEN** D stays `running` and no event is recorded
