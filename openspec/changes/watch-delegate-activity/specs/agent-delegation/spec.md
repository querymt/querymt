# Spec Delta

## ADDED Requirements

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
- **WHEN** a delegate is cancelled after its `shell` tool call started and then stayed silent past `wait_timeout_secs = 600`
- **THEN** the `delegation_cancelled` event has a `reason` containing `wait_timeout_secs`, `600` and `tool_call_start`
- **AND** the delegating agent's outcome message contains the same reason

#### Scenario: User cancellation has no reason
- **WHEN** the user cancels a delegation
- **THEN** the `delegation_cancelled` event has no `reason` field
