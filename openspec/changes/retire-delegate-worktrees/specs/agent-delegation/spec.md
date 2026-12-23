# Spec Delta

## ADDED Requirements

### Requirement: Delegations left running by an exited process are closed
Before a local parent session's actor accepts input, and before its load snapshot is served, each of its delegations that is `requested` or `running` and that no live process runs SHALL end with status `failed` and exactly one `delegation_failed` event. A delegation counts as run when this process executes it or its child session's run lease is held. The failure reason SHALL say that the process running the delegation exited.

#### Scenario: Running delegation of an exited process
- **WHEN** a parent session is loaded whose delegation D is recorded `running`, its child session's run lease is free, and this process does not execute D
- **THEN** D ends `failed` with one `delegation_failed` event whose reason says the process running the delegation exited

#### Scenario: Retained worktree is named on closure
- **WHEN** the closed delegation ran in an isolated worktree that is retained with edits
- **THEN** the failure reason also names the worktree and the `handoff_from` id to continue it, as for any failed isolated delegation

#### Scenario: Delegation running in another process is left alone
- **WHEN** the child session of a `running` delegation holds its run lease in another live process
- **THEN** the delegation stays `running` and no event is recorded

#### Scenario: Closing is idempotent
- **WHEN** two processes load the same parent session after its delegation's process exited
- **THEN** the delegation ends `failed` once, with exactly one `delegation_failed` event

#### Scenario: Remote parent is not reconciled
- **WHEN** the parent session is hosted on a remote node
- **THEN** its delegations are not closed by the loading process
