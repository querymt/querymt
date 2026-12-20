# Spec Delta

## MODIFIED Requirements

### Requirement: A watchdog cancellation states why
A delegation cancelled by the watchdog SHALL be reported with a reason that names `wait_timeout_secs`, its value in seconds and the delegate's last event kind and how long ago it was. The `delegation_cancelled` event SHALL carry the reason in an optional `reason` field, omitted for cancellations without one, and the delegating agent's outcome message SHALL contain it. No message SHALL describe an active delegate as inactive. A cancellation of an isolated delegation SHALL also state what became of its worktree (see "A cancelled or failed isolated delegation states what became of its worktree").

#### Scenario: Reason names the limit and the last event
- **WHEN** a delegate's last event was `tool_call_start` and it then stayed silent past `wait_timeout_secs = 600`
- **THEN** the `delegation_cancelled` event has a `reason` containing `wait_timeout_secs`, `600` and `tool_call_start`
- **AND** the delegating agent's outcome message contains the same reason

#### Scenario: User cancellation has no reason
- **WHEN** the user cancels a delegation that runs in a shared checkout
- **THEN** the `delegation_cancelled` event has no `reason` field

## ADDED Requirements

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
