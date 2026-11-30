# Spec Delta

## MODIFIED Requirements

### Requirement: Delegation by worktree handoff
A delegating session SHALL be able to run a new delegate in the isolated worktree of one of its earlier delegations by naming that delegation as `handoff_from` on the `delegate` call. Ownership SHALL move to the new delegate session before it runs; no worktree SHALL be allocated, and files, branch, index, baseline and retained results SHALL be unchanged. The previous owner SHALL become read-only.

#### Scenario: Reviewer takes over a coder's worktree
- **WHEN** session P delegated to `coder` as delegation D1 in isolated worktree W, D1 completed with edits, and P delegates to `reviewer` with `handoff_from = D1`
- **THEN** the reviewer's session owns W and runs in W's execution cwd with the coder's edits present
- **AND** no new worktree is created and W's branch, baseline and earlier results are unchanged
- **AND** loading the coder's session discloses read-only access with reason `owner_transferred` and the reviewer's session as current owner

#### Scenario: Handoff from a failed or cancelled delegation
- **WHEN** the delegation named by `handoff_from` failed or was cancelled after editing files in its retained worktree
- **THEN** the new delegate takes ownership of that worktree and sees those edits

#### Scenario: Handoff from a delegate that failed after compacting
- **WHEN** the delegate of D1 was compacted automatically and then failed, and P delegates again with `handoff_from = D1`
- **THEN** the new delegate starts with D1's latest compaction summary before its delegation prompt, and no summary request is sent for it

#### Scenario: Reviewer after a completed coder is not seeded
- **WHEN** the coder of D1 was compacted and completed, and P delegates to `reviewer` with `handoff_from = D1`
- **THEN** the reviewer's session starts without the coder's compaction summary, as before

#### Scenario: Second round after a review
- **WHEN** a delegate that ran by handoff in W has completed and P delegates again with `handoff_from = D1`
- **THEN** the new delegate takes ownership of W from the previous delegate

#### Scenario: Handoff is disclosed to the caller and hooks
- **WHEN** P calls `delegate` with `handoff_from`
- **THEN** the `delegation_requested` event and the `pre_delegation` hook input carry `handoff_from`
- **AND** the tool result discloses that the delegate runs in the existing worktree of that delegation rather than a new or shared checkout
