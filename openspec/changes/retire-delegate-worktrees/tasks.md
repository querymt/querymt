# Tasks

## 1. Keep commits on acceptance and merge

- [ ] 1.1 Add `History` (`Squash` | `Commits`) to `PrepareRequest`, `IntegrationPlan` and `HookRequest` (a message list) in `crates/agent-services/src/worktree/integrate.rs`. Implement the commit chain of design D1 in `RepositoryOps::prepare_integration`, `run_integration_hooks` and `finalize_integration` (`repo_ops.rs`, `hooks.rs`, `finalize.rs`):
  - linear check;
  - per-commit tree merge;
  - remainder commit;
  - fast-forward case;
  - trailers on every message;
  - one ref transaction;
  - intent with the commit list, and recovery of it (`recover.rs`).

  Squash stays byte-for-byte as today. Verify: `cargo check -p querymt-agent-services --all-targets`.
- [ ] 1.2 Add tests in `crates/agent-services/src/worktree/` (integration tests next to the existing acceptance tests). Each builds a repository and a delegate workspace with the test support:
  - `commits_are_kept_in_order`
  - `squash_stays_the_default`
  - `result_with_no_delegate_commits`
  - `fast_forward_onto_an_unmoved_commit_baseline`
  - `conflict_in_a_replayed_commit_refuses_everything`
  - `merge_commit_in_the_range`
  - `commit_msg_hook_sees_every_message`
  - `hook_rejects_one_kept_commit`
  - `repeated_acceptance_with_kept_commits`
  - `interrupted_kept_commit_integration_recovers`: fault injection at each `FinalizeStage`.

  Covers isolated-delegation / Commits are kept in order, Squash stays the default, Result with no delegate commits, Fast-forward onto an unmoved commit baseline, Conflict in a replayed commit refuses everything, Merge commit in the range, commit-msg hook sees every message, Hook rejects one kept commit, Repeated acceptance with kept commits. Verify: `cargo t-services -E 'test(/commits_are_kept_in_order|squash_stays_the_default|result_with_no_delegate_commits|fast_forward_onto_an_unmoved_commit_baseline|conflict_in_a_replayed_commit_refuses_everything|merge_commit_in_the_range|commit_msg_hook_sees_every_message|hook_rejects_one_kept_commit|repeated_acceptance_with_kept_commits|interrupted_kept_commit_integration_recovers/)'`.
- [ ] 1.3 Add the optional `history` property (`"squash"` | `"commits"`) to `accept_delegation_result` (`crates/agent-services/src/tools/builtins/accept_delegation_result.rs`). Update `schema_requires_both_identifiers_and_no_paths` to three properties with two required. Add `invalid_history_value`. Covers isolated-delegation / Invalid history value. Verify: `cargo t-services -E 'test(/accept_delegation_result::/)'`.
- [ ] 1.4 Add the keep-commits option to merge:
  - `MergeRequest` and `WorkspaceService::merge_workspace`;
  - `WorktreeOps::merge`;
  - native `/worktree merge --keep-commits` (`crates/agent-worktree/src/lib.rs` parse, help and descriptor in `crates/agent-core/src/slash/builtin.rs`);
  - `querymt/worktree/merge` `keepCommits`;
  - the simple API and Python `merge(keep_commits=...)` with its `.pyi` stub.

  Tests:
  - `merge_keeps_commits_and_skips_the_baseline_commit` (`crates/agent-services/src/worktree/ops_merge_tests.rs`)
  - `equivalent_keep_commits_merge_across_surfaces` (`crates/agent-worktree`, native and ACP paths)
  - the parse test for `--keep-commits`
  - a Python test in `crates/py/querymt-agent-py/tests/test_worktrees.py`

  Covers git-worktree-workspaces / Merge keeps commits and skips the baseline commit, Equivalent keep-commits merge across surfaces. Verify: `cargo t-services -E 'test(/merge_keeps_commits_and_skips_the_baseline_commit/)'` and `cargo t-worktree -E 'test(/equivalent_keep_commits_merge_across_surfaces|parse/)'`.
- [ ] 1.5 Docs:
  - `docs/docs/agent/worktrees.md`: "Accepting a delegate result" and "Merging a worktree" describe `history` and `--keep-commits`, the hook behaviour (pre-commit once, commit-msg per commit) and `history_not_linear` in the refusal codes table.
  - CHANGELOG Unreleased entry marked **BREAKING** (tool schema).
  - Verify: `rg -n 'history_not_linear|keep-commits' docs/docs/agent/worktrees.md`.
- [ ] 1.6 Checks for group 1, in order:
  - `cargo check -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core`
  - `cargo t-services`, `cargo t-worktree`, `cargo t-core`
  - `cargo fmt -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core -- --check`
  - `cargo cl-services`, `cargo cl-worktree`, `cargo cl-core`

## 2. Collection settings and the integrated test

- [ ] 2.1 Add `WorkspaceGcSettings { after_integration: bool, retain_refs_days: u32 }` as `WorkspaceSettings::gc` (`crates/agent-core/src/config/workspace.rs`), with defaults false and 30, `deny_unknown_fields`, the range check 0..=3650 at load, JsonSchema and doc comments. Pass it to `WorkspaceService` (`with_gc_settings`). Add tests `defaults`, `out_of_range_retention_is_rejected` and `gc_accepts_valid_values`, in the config tests, for both `[agent.workspace.gc]` and `[quorum.workspace.gc]`. Covers git-worktree-workspaces / Defaults, Out-of-range retention is rejected. Verify: `cargo t-config -E 'test(/workspace/)'` and `cargo t-core -E 'test(/workspace/)'`.
- [ ] 2.2 Add `RepositoryOps::contains_result(checkout, baseline, result)` (design D2) to the trait, the gix implementation and the test doubles in `repo_ops.rs`. Tests: `contains_result_true_after_hand_fast_forward`, `contains_result_false_for_unmerged_result`, `contains_result_false_after_revert`. Verify: `cargo t-services -E 'test(/contains_result_/)'`.

## 3. Worktree garbage collection

- [ ] 3.1 Implement `WorktreeOps::gc(host, repository, dry_run) -> GcReport` in a new `crates/agent-services/src/worktree/gc.rs`, following the classification of design D3:
  - reconcile missing checkouts of every non-removed lifecycle (prune the registration, mark `removed`, keep branch and refs);
  - archive and remove integrated or untouched idle workspaces through `run_follow_up`;
  - retry refused removals;
  - keep everything else with a reason code;
  - expire refs of removed workspaces (design D5);
  - support dry run.

  Verify: `cargo check -p querymt-agent-services --all-targets`.
- [ ] 3.2 Add tests in `crates/agent-services/src/worktree/gc_tests.rs`, one per scenario, each on a temporary repository with real worktrees and the in-memory registry. Covers the git-worktree-workspaces scenarios of the same names:
  - `dry_run_changes_nothing`
  - `reply_lists_kept_workspaces_with_a_reason`
  - `workspace_merged_by_hand_is_removed`
  - `accepted_workspace_left_behind_is_removed`
  - `edits_after_the_integrated_result_keep_the_workspace`
  - `earlier_refused_removal_is_retried`
  - `unmerged_work_is_kept`
  - `untouched_workspace_is_removed`
  - `directory_deleted_by_hand`
  - `interrupted_removal_is_left_to_recovery`
  - `old_integrated_refs_are_pruned` (removal time set in the record)
  - `refs_of_unintegrated_results_are_kept`

  Verify: `cargo t-services -E 'test(/gc_tests::/)'`.
- [ ] 3.3 Wire the surfaces:
  - native `/worktree gc [--dry-run]` (`NativeCommand::Gc`, parse, help, descriptor, durable reply rendering in `crates/agent-worktree/src/lib.rs`);
  - `querymt/worktree/gc` in the method list, with the typeshare `WorktreeGcReport`;
  - the simple API;
  - Python `worktrees.gc(dry_run=False)` with its `.pyi` stub.

  Tests in `crates/agent-worktree`: `collection_without_a_workspace_service` and `equivalent_collection_across_surfaces`, plus parse tests for `gc` and `gc --dry-run`; a Python test in `test_worktrees.py`. Covers git-worktree-workspaces / Collection without a workspace service, Equivalent collection across surfaces. Verify: `cargo t-worktree -E 'test(/collection_without_a_workspace_service|equivalent_collection_across_surfaces|parse/)'`.
- [ ] 3.4 Run collection after integration (design D6) in `AcceptDelegationResultTool::call` and `WorktreeOps::merge` when `after_integration` is on, adding the summary line to both replies. Tests: `acceptance_collects_a_worktree_merged_by_hand_earlier` and `collection_is_off_by_default`, in the acceptance tests of `crates/agent-services`. Covers git-worktree-workspaces / Acceptance collects a worktree merged by hand earlier, Collection is off by default. Verify: `cargo t-services -E 'test(/acceptance_collects_a_worktree_merged_by_hand_earlier|collection_is_off_by_default/)'`.
- [ ] 3.5 Check the desktop reply view for the new `gc` reply. In `crates/querymt-gpui/src/session/worktree_reply.rs`, the generic reply rendering must show the list. Add `gc_reply_lists_workspaces` there if a case is needed. Verify: `cargo t-gpui -E 'test(/worktree_reply/)'`.
- [ ] 3.6 Docs:
  - `docs/docs/agent/worktrees.md`: a "Cleaning up worktrees" section covering `gc`, its categories as a mermaid flowchart, dry run, reason codes, ref expiry and `after_integration`; the settings block lists `[agent.workspace.gc]`.
  - `docs/docs/agent/configuration.md`: the two keys with defaults and ranges.
  - CHANGELOG Unreleased entry.
  - Verify: `rg -n 'worktree gc|retain_refs_days' docs/docs/agent/worktrees.md docs/docs/agent/configuration.md`.
- [ ] 3.7 Checks for groups 2 and 3, in order:
  - `cargo check -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core -p querymt-agent-config`
  - `cargo t-services`, `cargo t-worktree`, `cargo t-core`, `cargo t-config`
  - `cargo fmt` for those packages with `-- --check`
  - `cargo cl-services`, `cargo cl-worktree`, `cargo cl-core`, `cargo cl-config`

## 4. Closing delegations left running

- [ ] 4.1 Check whether the kernel already raises a session-scoped extension stage at the two `reconcile_orphaned_run` call sites (`crates/agent-kernel/src/session/load_snapshot.rs`, the actor's input path). If not, add one (design D7) that is raised after run reconciliation, with the session id. Record which in the task note. Verify: `cargo check -p querymt-agent-kernel --all-targets`.
- [ ] 4.2 Handle the stage in the delegation extension (`crates/agent-delegation`):
  - for each `requested` or `running` delegation of the session, check in-process execution and the child's run lease;
  - for one that nobody runs, apply a compare-and-swap status update to `failed` (`crates/agent-sqlite/src/session/repo_delegation.rs`);
  - emit `delegation_failed` with the exited-process reason and the existing worktree disclosure;
  - skip remote-hosted parents.

  Verify: `cargo check -p querymt-agent-delegation --all-targets`.
- [ ] 4.3 Add tests in `crates/agent-delegation`:
  - `running_delegation_of_an_exited_process`
  - `retained_worktree_is_named_on_closure`
  - `delegation_running_in_another_process_is_left_alone` (lease held by a child process, as in the run-lease tests)
  - `closing_is_idempotent` (two loads)
  - `remote_parent_is_not_reconciled`

  Covers agent-delegation / Running delegation of an exited process, Retained worktree is named on closure, Delegation running in another process is left alone, Closing is idempotent, Remote parent is not reconciled. Verify: `cargo t-delegation -E 'test(/running_delegation_of_an_exited_process|retained_worktree_is_named_on_closure|delegation_running_in_another_process_is_left_alone|closing_is_idempotent|remote_parent_is_not_reconciled/)'`.
- [ ] 4.4 Docs: `docs/docs/agent/delegation.md` gains a short "Delegations of an exited process" paragraph, plus a CHANGELOG Unreleased entry. Verify: `rg -n 'exited' docs/docs/agent/delegation.md`.
- [ ] 4.5 Checks for group 4, in order:
  - `cargo check -p querymt-agent-kernel -p querymt-agent-delegation`
  - `cargo t-kernel`, `cargo t-delegation`
  - `cargo fmt -p querymt-agent-kernel -p querymt-agent-delegation -- --check`
  - `cargo cl-kernel`, `cargo cl-delegation`

## 5. Coder-team profile and integration

- [ ] 5.1 In `crates/agent/examples/confs/coder_team.toml`, set `[agent.workspace.gc] after_integration = true`. In `crates/agent/examples/prompts/coder_team_orchestrator.md`:
  - tell the orchestrator to pass `history = "commits"` when the coder reports commits that must stay separate (for example a rename-only commit), instead of asking the user to merge them by hand.

  Extend `coder_team_profile_loads` (`crates/agent/src/profiles.rs`) to assert `after_integration`. Verify: `cargo t-agent -E 'test(/profiles::/)'`.
- [ ] 5.2 Downstream:
  - `cargo tree -i querymt-agent-services --workspace --depth 1`, then the `t-` alias of each listed agent package;
  - `cargo t-agent`, `cargo cl-agent`;
  - `cargo t-gpui --no-run`;
  - the Python tests of `querymt-agent-py` (`PYO3_PYTHON` with Python 3.10 or newer, with the package's documented test command).
- [ ] 5.3 Manual check on this repository, recorded in the task note:
  - `/worktree gc --dry-run` lists the leftover `coder-team` worktrees with expected actions; `/worktree gc` removes the integrated ones; `git worktree list` and the `refs/qmt` count drop accordingly.
  - Loading session `01a25d67-ce92-709a-b79f-787b374513c5` closes delegation `01a2812e-d5df-75f3-a42b-709a255d87ec` as `failed`.
- [ ] 5.4 `openspec validate retire-delegate-worktrees --strict`.
