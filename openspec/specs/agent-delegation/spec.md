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
A delegation cancelled by the watchdog SHALL be reported with a reason that names `wait_timeout_secs`, its value in seconds and the delegate's last event kind and how long ago it was. The `delegation_cancelled` event SHALL carry the reason in an optional `reason` field, omitted for cancellations without one, and the delegating agent's outcome message SHALL contain it. No message SHALL describe an active delegate as inactive.

#### Scenario: Reason names the limit and the last event
- **WHEN** a delegate's last event was `tool_call_start` and it then stayed silent past `wait_timeout_secs = 600`
- **THEN** the `delegation_cancelled` event has a `reason` containing `wait_timeout_secs`, `600` and `tool_call_start`
- **AND** the delegating agent's outcome message contains the same reason

#### Scenario: User cancellation has no reason
- **WHEN** the user cancels a delegation
- **THEN** the `delegation_cancelled` event has no `reason` field
