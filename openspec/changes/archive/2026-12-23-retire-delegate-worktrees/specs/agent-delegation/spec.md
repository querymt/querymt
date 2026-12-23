# Spec Delta

## ADDED Requirements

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

### Requirement: Delegations run by a live process are left open
A `requested` or `running` delegation that a live process runs SHALL keep its status, and no event SHALL be recorded for it when its parent session is loaded. A delegation counts as run when this process executes it; when a live process holds its delegation lease (held by the process that executes it from accepting the request until its final status is recorded); when its child session's run lease is held; or, while it is `requested`, when its parent session's run lease is held.

#### Scenario: Delegation running in another process is left alone
- **WHEN** the child session of a `running` delegation holds its run lease in another live process
- **THEN** the delegation stays `running` and no event is recorded

#### Scenario: Delegation lease held by another process
- **WHEN** a `running` delegation's lease is held by another live process and its child session's run lease is free
- **THEN** the delegation stays `running` and no event is recorded

#### Scenario: Requested delegation of a live parent run is left alone
- **WHEN** a parent session is loaded while a live process holds its run lease and its delegation D is `requested`
- **THEN** D stays `requested` and no event is recorded
