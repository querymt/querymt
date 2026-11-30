# Spec Delta

## ADDED Requirements

### Requirement: A delegation handoff seeds the previous owner's compaction summary
When a delegation handoff is eligible for seeding and the previous owner's history holds a compaction summary, the delegate session SHALL start with a copy of the latest one as its first exchange, before its delegation prompt, without a model request. The ownership-transferred event SHALL then report that a summary was seeded.

#### Scenario: Delegation handoff seeds the previous owner's compaction summary
- **WHEN** the previous owner was compacted and its delegation failed, and a delegating session runs a delegate with `handoff_from` naming the delegation that created its workspace
- **THEN** the delegate's session starts with the previous owner's latest compaction summary as its first exchange, before its delegation prompt, and no summary request is sent
- **AND** the ownership-transferred event reports that a summary was seeded

#### Scenario: Seeded summary is older than the previous owner's last work
- **WHEN** the previous owner received tool results or replies after its latest compaction, and its workspace is handed to a delegate that is eligible for seeding
- **THEN** the seeded summary states that the previous owner continued after it, and that its later edits are in the workspace

#### Scenario: Seeding fails
- **WHEN** the seeded summary cannot be stored for the delegate session
- **THEN** the delegation fails before the delegate runs, and the workspace stays with the previous owner as when a delegate successor fails to start

### Requirement: Seeding applies only when the work is continued
A delegation handoff SHALL be eligible for seeding only when the previous owner (the session that owns the workspace when the handoff begins) is a delegate session of the delegating session, and its delegation failed or was cancelled, or targeted the same agent as the new delegation. An ineligible handoff SHALL seed no summary.

#### Scenario: Same agent continues a completed delegation
- **WHEN** the previous owner was compacted, its delegation completed, and the new delegation targets the same agent
- **THEN** the delegate's session starts with the previous owner's latest compaction summary, and the event reports that a summary was seeded

#### Scenario: Different agent after a completed delegation
- **WHEN** the previous owner was compacted, its delegation completed, and the new delegation targets a different agent
- **THEN** no summary is seeded and the event reports that no summary was seeded

## MODIFIED Requirements

### Requirement: Delegate session as handoff successor
A delegating session SHALL be able to move ownership of a ready workspace created by one of its delegations to a new delegate session, with the same owner checks, atomic transfer and announcement as an ownership handoff. The delegate session SHALL start without copied history beyond a seeded compaction summary and SHALL run only after it owns the workspace. Files, branch, index and baseline SHALL be unchanged, and a failed start SHALL never leave the workspace failed or without an owner.

#### Scenario: Delegation handoff to a delegate session
- **WHEN** a delegating session runs a delegate with `handoff_from` naming the delegation that created a ready workspace, and the previous owner was never compacted or is not eligible for seeding
- **THEN** the delegate's session owns the same checkout and branch, starts without copied history, and runs only after it owns the workspace
- **AND** a durable ownership-transferred event naming the workspace and the delegate session, with no summary seeded, is recorded on the previous owner's stream

#### Scenario: Delegate successor fails to start
- **WHEN** ownership has moved to a delegate session by delegation handoff and the delegate session then fails to start, before or after its actor started
- **THEN** the delegation fails, the workspace stays ready and is not marked failed, and the workspace is owned by either the previous owner or the delegate session, never by no session
- **AND** when it is back with the previous owner, that owner is writable again (not marked as handed off) and the workspace can be handed off again

### Requirement: Ownership handoff
The owner of a ready managed workspace SHALL be able to hand ownership to a new session in the same checkout on every management surface. The owner SHALL be local and idle, with no shared delegates. Ownership SHALL move atomically, leaving one owner or a recoverable intent. The new session SHALL start without history unless a summary is requested. Files, branch, index, and baseline SHALL be unchanged.

#### Scenario: Clean handoff from an idle owner
- **WHEN** the owner of a ready workspace requests a handoff without a summary
- **THEN** a new session owns the same checkout and branch, has no copied history, and is listed nested under the previous owner
- **AND** the response identifies the new session, previous session, workspace, and execution cwd

#### Scenario: Handoff with a summary
- **WHEN** a handoff explicitly requests a summary
- **THEN** the new session starts with a summary of the previous conversation and the response reports that it was seeded

#### Scenario: Handoff summary blocked by a hook
- **WHEN** a handoff requests a summary and a `pre_compaction` hook blocks it
- **THEN** the handoff is refused with `summary_blocked`, no session is created, and the owner keeps the workspace

#### Scenario: Handoff summary reuses a current compaction
- **WHEN** a handoff requests a summary and the owner's latest compaction summary is followed only by notices or tool records
- **THEN** the new session starts with that summary, no summary request is sent, and the response reports that it was seeded

#### Scenario: Owner still active
- **WHEN** the owner has a running turn, shared delegates, or execution in another process
- **THEN** the handoff is refused with `owner_active` and ownership is unchanged

#### Scenario: Not the owner or not ready
- **WHEN** a handoff targets a session that does not own a ready workspace, or a remote-hosted session
- **THEN** it is refused with a stable code and nothing is created

#### Scenario: Crash during handoff
- **WHEN** the process stops after the new session row is written but before ownership is transferred
- **THEN** recovery leaves the previous owner as the single owner or completes the transfer, and the new session never runs without ownership

#### Scenario: Native command reply
- **WHEN** `/worktree handoff` is issued from the owner session
- **THEN** the requesting client receives the handoff result in the prompt response `_meta["querymt.worktree"]`
- **AND** every client attached to the previous owner receives the ownership-transferred session update before that response, although the previous owner's actor was unloaded to complete the handoff
- **AND** no client bridge route is used to deliver either

#### Scenario: Handoff announced on every surface
- **WHEN** a handoff completes through the ACP extension, the simple API, or Python
- **THEN** a durable ownership-transferred event is recorded on the previous owner's session stream, naming the workspace, the successor session, and whether a summary was seeded
- **AND** a failure to record that event is logged and does not fail or undo the committed handoff
