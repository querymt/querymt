# Design

## Context

See proposal.md, Why. The code this builds on:

- **Integration.** `crates/agent-services/src/worktree/integrate.rs`:
  - `WorkspaceService::accept_delegation_result` and `merge_workspace` build an `IntegrationPlan` (`plan_integration`).
  - `integrate_under_gate` runs recovery, the replay guard (integration ref reachable from HEAD), then the repository-ops phases: `prepare_integration` (one `merge_trees(B0, HEAD, R)`, local-work protection, index lock), `apply_integration`, `run_integration_hooks`, `finalize_integration` (commit, compare-and-swap ref transaction with the create-only integration ref, index update).
  - Results carry `captured_head`, the worktree HEAD when they were captured (`WorkspaceService::retain_result`, `crates/agent-services/src/worktree/service.rs`).
- **Retirement.** `crates/agent-services/src/worktree/ops.rs` `WorktreeOps::retire_accepted` and `run_follow_up` apply `after_accept` with the archive and removal rules.
  - Removal safety is in `crates/agent-services/src/worktree/lifecycle.rs`: the preserved-by check compares the captured working tree with retained results; unique commits need a retained ref or integration proof.
  - `WorkspaceLifecycleManager::reconcile` moves only `Ready` records with a missing directory to `Missing`.
  - `RepositoryOps::prune_worktrees` (`repo_ops.rs`) prunes one registration.
- **Surfaces.**
  - Native command parsing is `crates/agent-worktree/src/lib.rs` `NativeCommand`; the ACP method list is in the same file (`querymt/worktree/*`); the descriptors are in `crates/agent-core/src/slash/builtin.rs`.
  - The tool is `crates/agent-services/src/tools/builtins/accept_delegation_result.rs`.
  - Settings are `crates/agent-core/src/config/workspace.rs` `WorkspaceSettings`.
- **Run reconciliation.** `crates/agent-kernel/src/session/run_reconcile.rs` `reconcile_orphaned_run` closes orphaned runs of a session. It is called from the two load-snapshot paths (`crates/agent-kernel/src/session/load_snapshot.rs`) and actor materialization (`crates/agent-kernel/src/agent/session_materializer.rs`). Delegations live in `crates/agent-delegation/src/core.rs`. Their status is stored through `crates/agent-sqlite/src/session/repo_delegation.rs`.

## Goals / Non-Goals

**Goals**
- Every way a worktree's work reaches the source branch (acceptance, merge, by hand) ends in a removable workspace.
- One command cleans up what is safe and explains the rest.
- Keeping commits uses the same transaction and protections as squashing.

**Non-Goals** (design level)
- No new lifecycle state and no DB migration.
- No change to the removal safety rules themselves. `gc` only calls them.

## Decisions

### D1. Keep-commits is a chain of tree merges inside the existing transaction

`PrepareRequest` gains `history: History` (`Squash` | `Commits`).

For `Commits`, `prepare_integration`:

1. Lists the commits from the baseline (exclusive) to the result's `captured_head` along first parents. If any of them has more than one parent, it refuses with `history_not_linear`.
2. Starts from `prev = HEAD tree`. For each commit `Ci` it computes `merge_trees(parent(Ci).tree, prev, Ci.tree)`, stopping at the first conflict, which yields `Conflicted` with that merge's paths.
3. If `R.tree != captured_head.tree`, merges the remainder: `merge_trees(captured_head.tree, prev, R.tree)`.
4. Runs local-work protection on the overall delta `B0 -> R`, as today. The touched set is `HEAD -> final tree`.

`PreparedIntegration` keeps the planned list of (tree, message, author) steps.

- **Apply** writes the final tree's touched paths, as today.
- **Hooks:**
  - `pre-commit` runs once on the final contents. It sees what the branch will hold.
  - `prepare-commit-msg` and `commit-msg` run once per planned commit, in order. A rejection rolls back as today.
  - `HookRequest` carries a list of messages instead of one.
- **Finalize:**
  - Writes the commit objects as a chain on HEAD, keeping each original author. The committer is the configured identity.
  - Appends the four `QueryMT-*` trailers to every message.
  - Updates the branch to the last commit and creates the integration ref pointing at it, in one ref transaction.
  - The intent file records the commit list, so `recover_integration` completes or rolls back as for one commit.

**Limit: a later integration of the same workspace.** Step 1 always starts at the workspace baseline, so a later keep-commits integration of a workspace that was already integrated replays commits the target already holds. Their trees then conflict with the target's current content and the integration is refused with `Conflicted`, changing nothing. Such an integration should use squash, which merges the one overall delta and replays no earlier commit; like any squash from that baseline, it still conflicts where the continued work changes lines the earlier integration already changed. (Starting the range after an earlier integrated result was considered and not adopted: DEV-39, user decision.)

**Fast-forward.** When HEAD equals the baseline commit, every replayed merge is a clean fast-forward of its tree, and `R.tree == captured_head.tree`. In that case finalize moves the branch to `captured_head` and writes no new objects. This happens with `commit`-mode baselines; a current-working-tree baseline commit is never on the source branch.

```mermaid
flowchart LR
    B0[baseline B0] --> C1[delegate C1] --> C2[delegate C2] --> H[captured_head]
    H -. uncommitted .-> R[result R]
    S[source HEAD] --> C1x["C1' (merge C1 onto HEAD)"] --> C2x["C2'"] --> Rx["remainder commit (objective)"]
```

Alternatives:
- *Call `git cherry-pick`.* The workspace code runs without a Git executable (requirement "Repository operations do not require a Git executable") and needs the compare-and-swap and intent recovery it already has.
- *Run pre-commit per commit.* That would mean writing every intermediate tree to the source checkout and restoring it. That costs more, and the user's hooks would see contents the branch never ends on except transiently.

### D2. "Integrated" is decided read-only

A new `RepositoryOps::contains_result(checkout, baseline, result) -> bool` computes `merge_trees(B0, HEAD, R)` without taking the index lock and returns whether it equals HEAD's tree. This is the same test `prepare_integration` uses for `NoChanges`.

`gc` treats a workspace as integrated when either:
- its latest retained result's integration ref resolves to a commit reachable from the source branch head (the replay guard's test); or
- `contains_result` is true.

The second covers a hand fast-forward, and a merge by another tool. The source checkout is found as for merge: the creating session's effective cwd, else the recorded source cwd (`merge_target_cwd`).

### D3. `gc` is one operation in `WorktreeOps`, run per repository

`WorktreeOps::gc(host, repository, dry_run) -> GcReport` lives in a new module `crates/agent-services/src/worktree/gc.rs`. It lists the repository's records by `common_dir` (`idx_workspaces_common_dir`) and classifies each in this order:

```mermaid
flowchart TD
    A[record not removed] --> P{provisioning or removing?}
    P -- yes --> K1[kept: recovery_needed]
    P -- no --> M{checkout directory exists?}
    M -- no --> X[prune registration, mark removed: reconciled]
    M -- yes --> O{owner idle?}
    O -- no --> K2[kept: owner_active]
    O -- yes --> I{integrated, or no changes beyond baseline?}
    I -- no --> K3[kept: not_integrated]
    I -- yes --> R[archive + remove via run_follow_up]
    R -- refused --> K4[kept: refusal code]
    R -- ok --> D[removed]
```

- Records already `removed` go through the ref-expiry step (D5).
- **Dry run** takes the same path but stops before every mutation. "Owner idle" is read from the live sessions of the collecting process (`OwnerHost::ensure_idle`) without taking the lease, so a dry run can differ from a later real run when an owner starts working in between, or when a session in another process holds the checkout's activity lease: the dry run lists it as `removed`, the real run keeps it as `owner_active` (DEV-37). The reply says so.
- **Mark removed for a missing checkout.** It uses the registry's lifecycle transition from the observed lifecycle to `Removed`, after `prune_worktrees`, and writes a `last_error` diagnostic naming gc. The branch and refs stay; the reply lists them as retained, like a removal does.
- **Concurrency.** Each workspace's archive and removal take the existing activity lease, as `/worktree remove --archive` does. `gc` holds no repository-wide lock, so two concurrent collections each skip the workspaces the other holds (`owner_active`).

The surfaces wire it as the other operations do:
- the native `NativeCommand::Gc { dry_run }` with a reply rendered through the existing worktree reply path, which is durable like merge replies;
- `querymt/worktree/gc` in the method list, with a typeshare `WorktreeGcReport`;
- the simple API and Python `worktrees.gc(dry_run=False)`.

### D4. Settings

`WorkspaceSettings` gains `gc: WorkspaceGcSettings { after_integration: bool, retain_refs_days: u32 }`, with `#[serde(default, deny_unknown_fields)]` and a validated range of 0..=3650. It reaches `WorkspaceService` like `after_accept` (`service.rs` `with_after_accept`): a new `with_gc_settings`.

### D5. Ref expiry uses the removed record's `updated_at`

The transition to `removed` sets `updated_at`, and nothing updates a removed record afterwards, so `updated_at` is the removal time. No new column is needed.

For a removed workspace older than `retain_refs_days`, whose every `workspace_results` row has a reachable integration ref or `contains_result` true, **and whose branch tip is held** (DEV-12, user decision), `gc` deletes, in one ref transaction and by exact name with the id each was checked at, the `result_ref` of every `workspace_results` row, `refs/qmt/integrations/<id>/<result_commit>` of every row, `refs/qmt/baselines/<id>` and branch `qmt/workspace/<id>`; no prefix is deleted, so a ref under `refs/qmt/results/<id>/` with no row (a crash between `create_ref_if_absent` and `record_result`) stays and is not reported; while any checkout has `qmt/workspace/<id>` checked out every ref and the branch stay and the workspace is not listed; when the source HEAD moved between the checks and the deletion nothing is deleted and the workspace is `kept` with `check_failed` (DEV-14, user decision).

The branch tip is held when it is reachable from a retained result ref of the workspace or from the source branch head, or when `contains_result(source, baseline, tip)` is true. Otherwise (the branch has commits no result captured and the source branch lacks them, which includes a workspace with no results and commits on its branch) `gc` keeps every ref and the branch. A missing branch counts as held. The tip that was checked is passed as the expected id of the branch in the `exact` list of `delete_refs`, so a branch that moved after the check fails the transaction and deletes nothing; that case keeps the workspace's refs and is reported, not treated as a failure of the collection.

The records stay; they are history, and the session that owned the workspace still names it.

### D6. Collection after integration runs after the follow-up

In `AcceptDelegationResultTool::call`, after `retire_accepted`, and in `WorktreeOps::merge` after its follow-up: when `after_integration` is on and the outcome is `Integrated`, `AlreadyIntegrated` or `NoChanges`, run `gc(repository, dry_run = false)`. It needs the same `OwnerHost` the follow-up uses. The tool reply and the merge reply gain one line: counts per action, and the kept workspaces with reason codes. A gc error is reported on that line and does not change the integration outcome.

### D7. Stale delegations are closed by the delegation extension at the run-reconcile points

The kernel cannot name the delegation package. So the kernel gets a reconcile stage, a session-scoped extension hook raised next to `reconcile_orphaned_run` at the two load-snapshot paths and actor materialization, with the session id. The delegation extension handles it: for each delegation of that session with status `Requested` or `Running` it checks four things:

- whether this process executes it (the delegation registry in `core.rs`);
- whether the delegation's own lease is held, `<run-lease-root>/delegations/<public_id>.lock`. The process that executes a delegation takes it when the listener accepts the request and holds it until the final status is written (DEV-33);
- whether the child session's run lease is held (the lease check `run_reconcile.rs` uses);
- for a `Requested` delegation, whether the parent session's run lease is held (the delegate tool records inside the parent's run, which waits on the delegation; DEV-31).

If none holds, it moves the status `Running|Requested -> Failed` with a compare-and-swap on status (`repo_delegation.rs`), so a second process changes nothing. It then emits `delegation_failed` with the reason built by the existing worktree-disclosure code (`core.rs`, the text that names a retained worktree and its `handoff_from` id), prefixed with "the process running this delegation exited".

Remote-hosted parents are skipped, as run reconciliation skips them. If the kernel already has a session-load extension stage, it is used instead of adding one. Task 4.1 checks this first.

Alternative: close stale delegations at runtime start for every session. Rejected because it is expensive with thousands of sessions, and the run lease answers the question per session anyway.

## Risks / Trade-offs

- **[Risk] `contains_result` says "integrated" for a result whose changes were reverted on the branch after a hand merge.** → The tree merge then shows changes, so it says not integrated. It is only "integrated" when the branch holds the content now, which is what removal needs.
- **[Risk] A long collection inside an acceptance slows the orchestrator.** → Collection is per repository, and only touches workspaces that pass cheap checks first (directory exists, owner idle). It is off by default. The coder-team profile, which turns it on, has a few dozen workspaces per repository.
- **[Risk] Keep-commits rewrites author dates.** → Commit objects keep author name, email and date. Only the committer is the configured identity. This is documented.
- **[Risk] Ref expiry deletes the last pointer to a commit someone wanted.** → Only for workspaces whose every result is on the branch. The default is 30 days, and `retain_refs_days` is configurable.
- **[Trade-off] `pre-commit` runs once for a kept-commit chain.** A hook that checks each commit separately (for example, every commit must build) cannot do that here. This is documented.

## Migration Plan

- No data migration.
- Existing leftover worktrees are cleaned by running `/worktree gc --dry-run`, then `/worktree gc`, in each repository.
- Records already pointing at deleted directories are marked `removed` by the first collection.
- The stale `running` delegation is closed the next time its parent session is loaded.
- Rollback: the new operation and argument are additive. Kept-commit integrations are ordinary commits.

## Open Questions

- Whether `/worktree gc` should also offer `--all-repositories` for the storage root. Deferred: per-repository collection covers the reported case, and the reply already lists everything of that repository.
