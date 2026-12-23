# Spec Delta

## ADDED Requirements

### Requirement: Merge can keep the worktree's commits
Merge SHALL accept a keep-commits option (native `--keep-commits`, `keepCommits` on `querymt/worktree/merge`, and the equivalent on the simple API and Python). With it, merge SHALL integrate the merged version as acceptance with `history = "commits"` does, under the same protections, with the merge subject `Merge worktree <branch>` for the commit of the uncommitted remainder.

#### Scenario: Merge keeps commits and skips the baseline commit
- **WHEN** a worktree created with a current-working-tree baseline holds two commits after its baseline, and `/worktree merge --keep-commits` runs
- **THEN** the source branch gains those two commits in order, and the baseline commit is not among them

#### Scenario: Equivalent keep-commits merge across surfaces
- **WHEN** the same worktree state is merged with keep-commits through native `/worktree merge --keep-commits` and through `querymt/worktree/merge` with `keepCommits: true`
- **THEN** both report the same outcome, the same commit list and the same changed paths

### Requirement: Worktree garbage collection reports every workspace of the repository
A `gc` operation SHALL exist on every management surface (native `/worktree gc [--dry-run]`, `querymt/worktree/gc`, the simple API, Python). It SHALL consider every workspace record of the issuing session's repository that is not `removed`. The reply SHALL list each with its id, branch, lifecycle before and after, action (`removed`, `reconciled`, `refs_pruned`, `kept`) and, for `kept`, a reason code.

#### Scenario: Dry run changes nothing
- **WHEN** `/worktree gc --dry-run` runs in a repository with one integrated idle workspace and one missing checkout
- **THEN** the reply lists both with the action each would get, and no record, ref, branch or directory changes

#### Scenario: Reply lists kept workspaces with a reason
- **WHEN** `/worktree gc` runs and one workspace's owner has a running turn
- **THEN** that workspace is listed as `kept` with reason `owner_active`

#### Scenario: Collection without a workspace service
- **WHEN** `gc` is invoked on an agent without a workspace service
- **THEN** ACP and native surfaces return `workspace_service_unavailable`

#### Scenario: Equivalent collection across surfaces
- **WHEN** `gc` with dry run is invoked through native `/worktree gc --dry-run` and through `querymt/worktree/gc` on the same state
- **THEN** both report the same workspaces, actions and reason codes

### Requirement: Collection removes integrated workspaces
`gc` SHALL archive and remove, under the conservative removal rules, a `ready` or `archived` workspace whose owner is idle and whose latest retained result is integrated into its source checkout's current branch. A result counts as integrated when its integration record is reachable from that branch, or when merging it onto that branch changes nothing. A refused removal SHALL be reported as `kept` with the refusal code.

#### Scenario: Workspace merged by hand is removed
- **WHEN** a worktree's latest result was fast-forwarded into the source branch by hand, its checkout is clean, and its owner is idle
- **THEN** `/worktree gc` archives and removes it and reports the retained refs

#### Scenario: Accepted workspace left behind is removed
- **WHEN** a workspace's result was integrated by `accept_delegation_result` with `after_accept = "keep"`, and its owner is idle
- **THEN** `/worktree gc` archives and removes it

#### Scenario: Edits after the integrated result keep the workspace
- **WHEN** a workspace's latest result is integrated but its checkout has edits no retained result holds
- **THEN** the workspace is archived, removal is refused, and it is listed as `kept` with `unpreserved_content`

#### Scenario: Earlier refused removal is retried
- **WHEN** an `archived` workspace's earlier removal was refused for unpreserved content, and its working state now matches its integrated result
- **THEN** `/worktree gc` removes it

### Requirement: Collection never removes unintegrated work
`gc` SHALL NOT archive or remove a workspace whose latest retained result is not integrated, or which has no retained result but has commits or working changes beyond its baseline. Such a workspace SHALL be listed as `kept` with reason `not_integrated`. A workspace with no changes beyond its baseline and an idle owner SHALL be removed.

#### Scenario: Unmerged work is kept
- **WHEN** a workspace holds a published result that was never merged and the source branch does not contain its changes
- **THEN** `/worktree gc` lists it as `kept` with `not_integrated` and changes nothing about it

#### Scenario: Untouched workspace is removed
- **WHEN** a workspace has no commits, no working changes beyond its baseline and an idle owner
- **THEN** `/worktree gc` archives and removes it

### Requirement: Collection reconciles missing checkouts
For a workspace in `ready`, `archived`, `failed` or `missing` whose checkout directory no longer exists, `gc` SHALL prune its Git worktree registration and mark it `removed`. It SHALL keep its branch and retained refs, and report them. Records in `provisioning` or `removing` SHALL be left to recovery and listed as `kept` with reason `recovery_needed`.

#### Scenario: Directory deleted by hand
- **WHEN** an `archived` workspace's checkout directory was deleted outside QueryMT
- **THEN** `/worktree gc` marks it `removed`, `git worktree list` no longer shows it, and its branch still exists

#### Scenario: Interrupted removal is left to recovery
- **WHEN** a workspace is in `removing` after an interrupted removal
- **THEN** `/worktree gc` lists it as `kept` with `recovery_needed` and names `/worktree recover`

### Requirement: Retained references of integrated workspaces expire
`gc` SHALL delete the retained result, baseline and integration refs and the managed branch of a workspace removed more than `retain_refs_days` days ago when every retained result is integrated, no checkout has the branch checked out, and its tip is held: reachable from a retained result or the source branch, or merging it onto the source branch changes nothing. Otherwise it SHALL keep all of them. `retain_refs_days = 0` makes them old enough at the first collection after removal.

#### Scenario: Old integrated refs are pruned
- **WHEN** a workspace was removed 40 days ago, all its results are integrated, its branch holds no other commit and is not checked out, and `retain_refs_days` is 30
- **THEN** `/worktree gc` deletes the result and integration refs of its recorded results, `refs/qmt/baselines/<id>` and `qmt/workspace/<id>` and reports `refs_pruned`

#### Scenario: Refs of unintegrated results are kept
- **WHEN** a workspace was removed 40 days ago and one of its results is not integrated
- **THEN** its refs and branch are kept

#### Scenario: Branch commits beyond the results keep the refs
- **WHEN** a workspace was removed 40 days ago, all its results (or none) are integrated, and its branch holds a commit that no retained result and the source branch contain and whose changes merging onto the source branch would add
- **THEN** all its refs and its branch are kept

#### Scenario: Checked-out branch keeps the refs
- **WHEN** a workspace was removed 40 days ago, all its results are integrated, and a checkout still has `qmt/workspace/<id>` checked out
- **THEN** all its refs and its branch are kept and the workspace is not listed

### Requirement: Collection settings
`[agent.workspace.gc]` SHALL accept `after_integration` (boolean, default `false`) and `retain_refs_days` (integer 0 to 3650, default 30). An unknown key, a value of the wrong type, or `retain_refs_days` outside its range SHALL fail the load with an error naming the key. The same table SHALL be accepted under `[quorum.workspace]`.

#### Scenario: Defaults
- **WHEN** a configuration enables `[agent.workspace]` without a `gc` table
- **THEN** `after_integration` is `false` and `retain_refs_days` is 30

#### Scenario: Out-of-range retention is rejected
- **WHEN** `[agent.workspace.gc] retain_refs_days = 5000`
- **THEN** loading fails with an error naming `retain_refs_days` and its range

### Requirement: Collection after an integration
With `after_integration = true`, a successful acceptance or merge (`merged`, `already_merged` or `no_changes`) SHALL run `gc` on the target repository after its own follow-up, and its reply SHALL report a summary: counts per action. A collection failure SHALL be reported in the reply and SHALL NOT undo the integration.

#### Scenario: Acceptance collects a worktree merged by hand earlier
- **WHEN** `after_integration = true`, a sibling worktree's result was fast-forwarded by hand earlier, and the parent accepts another delegation's result
- **THEN** the acceptance reply reports the integration and that one workspace was removed by collection

#### Scenario: Collection is off by default
- **WHEN** `after_integration` is not set and a result is accepted
- **THEN** no workspace other than the accepted one is archived or removed
