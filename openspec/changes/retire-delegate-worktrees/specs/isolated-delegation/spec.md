# Spec Delta

## ADDED Requirements

### Requirement: Acceptance can keep the delegate's commits
`accept_delegation_result` SHALL accept an optional `history`, `"squash"` (default) or `"commits"`. With `"commits"` it SHALL replay, in order, each commit between the baseline and the head the result was captured on, keeping message and author and adding the QueryMT trailers. A commit for the result's uncommitted remainder SHALL follow, with the objective as subject. All of it SHALL be one compare-and-swap branch update.

#### Scenario: Commits are kept in order
- **WHEN** the delegate of D1 committed "rename only" and then "fix callers", left one uncommitted edit, and the parent accepts D1's result with `history = "commits"`
- **THEN** the parent's branch gains three commits: "rename only", "fix callers", then one with the objective as subject that holds the uncommitted edit
- **AND** each commit carries the `QueryMT-Delegation`, `QueryMT-Workspace`, `QueryMT-Result` and `QueryMT-Baseline` trailers and keeps its original author

#### Scenario: Squash stays the default
- **WHEN** the parent accepts a result with several delegate commits and no `history`
- **THEN** exactly one commit is created, as before

#### Scenario: Result with no delegate commits
- **WHEN** the delegate committed nothing and the parent accepts with `history = "commits"`
- **THEN** exactly one commit with the objective as subject is created

#### Scenario: Fast-forward onto an unmoved commit baseline
- **WHEN** the workspace's baseline is the commit the parent's branch still points to, the delegate's commits hold the whole result, and the parent accepts with `history = "commits"`
- **THEN** the branch moves to the delegate's last commit and no new commit object is created

#### Scenario: Conflict in a replayed commit refuses everything
- **WHEN** the second of three delegate commits conflicts with the parent's branch
- **THEN** acceptance reports a conflict naming the paths, and the branch, index and files are unchanged

#### Scenario: Merge commit in the range
- **WHEN** the commits between the baseline and the captured head include a merge commit
- **THEN** acceptance is refused with `history_not_linear` and nothing changes

#### Scenario: Invalid history value
- **WHEN** `accept_delegation_result` is called with `history = "rebase"`
- **THEN** the call fails as an invalid argument naming `history` and its allowed values, and nothing changes

### Requirement: Kept commits pass the same protections as a squashed result
With `history = "commits"`, acceptance SHALL refuse paths with local state, run the pre-commit hook once on the final contents and the commit-msg hooks for every created commit, and record the integration so a repeated acceptance reports the last created commit. A hook rejection SHALL leave branch, index and files unchanged.

#### Scenario: commit-msg hook sees every message
- **WHEN** a commit-msg hook records each message it is given, and a result with two delegate commits is accepted with `history = "commits"`
- **THEN** the hook ran for each of the three commit messages

#### Scenario: Hook rejects one kept commit
- **WHEN** the commit-msg hook rejects the second kept commit
- **THEN** acceptance is refused with `commit_rejected`, and the branch, index and touched paths are unchanged

#### Scenario: Repeated acceptance with kept commits
- **WHEN** a result accepted with `history = "commits"` is accepted again
- **THEN** the reply reports the last commit of the first acceptance and no commit is created
