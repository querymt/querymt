# Proposal

## Why

Managed worktrees are only cleaned up on the happy path: `accept_delegation_result` (or `/worktree merge --remove`) integrates a result and `after_accept = "remove"` removes the worktree. A week-long `coder-team` run (session `01a25d67-ce92-709a-b79f-787b374513c5`) left these behind:

- **Worktrees never accepted.** 12 of its 75 worktrees are still `ready`, and 10 of those never had `accept_delegation_result` called. The user fast-forwarded results by hand, because acceptance makes one squashed commit and the plan needed a rename-only commit kept separate. Two others ended in a merge conflict.
- **Refused removals.** 5 are `archived` with "removal refused", and some of those directories the user deleted by hand. The database still lists them; reconciliation only moves `ready` records to `missing`.
- **A stale delegation.** One delegation reads `running` since Dec 16. Its process exited and nothing closed it.
- **Across all projects:**
  - the database lists 101 `ready` and 19 `archived` worktrees, the oldest from October;
  - `~/.qmt/worktrees` holds 2.6 GB;
  - the repository carries 846 `refs/qmt/*` refs and 145 `qmt/workspace/*` branches.
- **No sweep exists.** There is no command that cleans up by "already integrated" or by age.

Cleanup has to cover the paths a long run actually takes: manual merges, conflicts, refusals, crashes. It also needs an integration mode that keeps commits, so that a user is not pushed into merging by hand.

## What Changes

**Keeping commits on integration**
- `accept_delegation_result` gains an optional `history` argument:
  - `"squash"` (default): one commit, as today.
  - `"commits"`: replays each commit the delegate made after its baseline, in order, keeping its message and author with QueryMT trailers added. Then one commit for any part of the result that was not committed, with the objective as subject.
- The safety rules stay the same:
  - refusal on local state;
  - conflict reporting, where a conflict in any replayed commit refuses the whole integration;
  - commit hooks;
  - compare-and-swap branch update;
  - repeated-acceptance detection.
- A range that contains a merge commit is refused with `history_not_linear`.
- `/worktree merge` and every merge surface gain the same choice (`--keep-commits`).
- When the target branch is still at a `commit`-mode baseline, keeping commits fast-forwards the branch to the delegate's commits unchanged.

**Garbage collection of managed worktrees**
- New operation `gc` on every management surface: native `/worktree gc [--dry-run]`, `querymt/worktree/gc`, the simple API and Python. It works on the workspaces of the issuing session's repository and reports every workspace it looked at with what it did, or why not. It:
  - reconciles records whose checkout directory is gone (also `archived` and `failed` ones), prunes their Git worktree registration and marks them `removed`, keeping their branch and refs;
  - archives and removes, under the existing conservative removal rules, idle-owned workspaces whose latest result is already integrated. Integrated means an integration record exists, or the source branch already contains the delta, which covers a result merged by hand;
  - retries removal of `archived` workspaces whose earlier removal was refused;
  - deletes the retained refs and branch of a `removed` workspace once every result of it is integrated and it was removed more than `retain_refs_days` days ago;
  - only reports workspaces that are not integrated. It never removes them.
- New settings `[agent.workspace.gc]`:
  - `after_integration` (boolean, default `false`): run the same collection on the target repository after each successful acceptance or merge, and report it in that reply.
  - `retain_refs_days` (integer 0..=3650, default 30): how long refs of integrated, removed workspaces are kept.

**Closing delegations left running**
- When a parent session is loaded or its actor starts, delegations of that session still `requested` or `running` are closed as `failed` when no process runs them. The failure reason says the process that ran the delegation exited. The `delegation_failed` event and the worktree disclosure follow the existing rules, so a retained worktree is named with its `handoff_from` id.

## Non-goals

- Status tools for the orchestrator (listing delegations, results and worktrees from a tool call). That is a later change.
- Removing worktrees that hold unintegrated work, by age or otherwise. `gc` reports them; `/worktree remove` stays the only way.
- Cleaning up the lock files under the storage root (`activity/`, `batch-locks/`, `gates/`). Deleting a lock file another process may open races with that process.
- Pruning `sessions.run-leases`. That belongs to `session-run-lifecycle`.
- Locking managed worktrees against external `git worktree prune`. That is `lock-managed-worktrees`; `gc` must honour its locks when both land.
- Rewriting the history of a result (squashing some commits but not others, reordering).
- A scheduled background sweep. Collection runs on request or after an integration.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `isolated-delegation`: acceptance can keep the delegate's commits (`history`).
- `git-worktree-workspaces`:
  - merge can keep the worktree's commits;
  - new `gc` operation with its categories, report and dry run;
  - reconciliation of missing checkouts for every non-removed lifecycle;
  - expiry of retained refs;
  - `[agent.workspace.gc]` settings and collection after integration.
- `agent-delegation`: delegations left `requested` or `running` by an exited process are closed when their parent session is loaded.

## Impact

**Packages**
- `querymt-agent-services`: worktree integrate, lifecycle, ops and a new gc module; the `accept_delegation_result` tool.
- `querymt-agent-core`: `WorkspaceSettings`, native command descriptors.
- `querymt-agent-worktree`: native `/worktree gc` and `--keep-commits` parsing and replies.
- `querymt-agent-delegation`: closing stale delegations.
- `querymt-agent-config` and `querymt-agent`: config docs, the simple API, embedded example profiles.
- `querymt-agent-py`: Python `worktrees.gc`, merge option.
- `querymt-gpui`: renders the new `/worktree gc` reply through the existing worktree reply view; a follow-up only if the reply needs its own layout.
- No feature flags change.

**Tool**
- `accept_delegation_result` gains the optional `history` property. Its schema has three properties instead of two.
- **BREAKING** for clients that validate the tool schema strictly.

**Config**
- New table `[agent.workspace.gc]` with `after_integration` and `retain_refs_days`. Additive.

**ACP**
- New `querymt/worktree/gc` request.
- `querymt/worktree/merge` gains `keepCommits`.
- Typeshare types for the gc report are consumed by `querymt-gpui`.

**Unchanged**
- No session DB schema change: `workspaces.lifecycle` already has `missing` and `removed`, and delegation status already has `failed`.
- No Extism or provider change.

**Docs and changelog**
- `docs/docs/agent/worktrees.md` (gc, keep commits, settings), `docs/docs/agent/configuration.md`, `docs/docs/agent/delegation.md` (stale delegations).
- A CHANGELOG Unreleased entry.

**Coordination**
- This change updates the `coder-team` profile from `tune-coder-team-for-long-runs`:
  - `coder_team.toml` sets `[agent.workspace.gc] after_integration = true`;
  - the orchestrator prompt uses `history = "commits"` for results whose commits must stay separate.
  - If this change lands first, it edits today's prompt in the same way.
- `lock-managed-worktrees` adds locks that `gc` honours.
