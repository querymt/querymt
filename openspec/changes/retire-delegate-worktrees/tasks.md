# Tasks

## 1. Keep commits on acceptance and merge

- [x] 1.1 Add `History` (`Squash` | `Commits`) to `PrepareRequest`, `IntegrationPlan` and `HookRequest` (a message list) in `crates/agent-services/src/worktree/integrate.rs`. Implement the commit chain of design D1 in `RepositoryOps::prepare_integration`, `run_integration_hooks` and `finalize_integration` (`repo_ops.rs`, `hooks.rs`, `finalize.rs`):
  - linear check;
  - per-commit tree merge;
  - remainder commit;
  - fast-forward case;
  - trailers on every message;
  - one ref transaction;
  - intent with the commit list, and recovery of it (`recover.rs`).

  Squash stays byte-for-byte as today. Note (DEV-2, accepted): a result row without `captured_head` keeps no commits, so `commits` makes the single remainder commit. A result that is itself the captured head or one of its ancestors (a branch commit selected with `--commit`) ends the range at the result. DEV-1 (arbiter, b): a fast-forward is taken only when the hooks left both the tree and every cleaned message as planned; otherwise the chain is written with trailers. Test `fast_forward_keeps_a_message_hook_edit` (finalize or acceptance tests): a commit-msg hook that edits a message on an unmoved commit baseline produces new commits with the edited message. DEV-10 (arbiter, a): `IntegratedCommit.fast_forward` and the persisted `IntegrationIntent.fast_forward` (serde default false, restored by `recover_integration`) mark a fast-forward; `accept_delegation_result` then says the branch was moved forward onto the delegate's own commits and none was created, and keeps the existing 'was created on branch' wording otherwise. Test `a_fast_forward_is_not_described_as_creating_commits` (accept_delegation_result tests). Verify: `cargo t-services -E 'test(/a_fast_forward_is_not_described_as_creating_commits|fast_forward_onto_an_unmoved_commit_baseline/)'`. Verify: `cargo check -p querymt-agent-services --all-targets`.
- [x] 1.2 Add tests in `crates/agent-services/src/worktree/` (integration tests next to the existing acceptance tests). Each builds a repository and a delegate workspace with the test support:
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
  - `fast_forward_keeps_a_message_hook_edit`

  Covers isolated-delegation / Commits are kept in order, Squash stays the default, Result with no delegate commits, Fast-forward onto an unmoved commit baseline, Conflict in a replayed commit refuses everything, Merge commit in the range, commit-msg hook sees every message, Hook rejects one kept commit, Repeated acceptance with kept commits. DEV-1 (arbiter, b): a fast-forward is taken only when the hooks left both the tree and every cleaned message as planned; otherwise the chain is written with trailers. Test `fast_forward_keeps_a_message_hook_edit` (finalize or acceptance tests): a commit-msg hook that edits a message on an unmoved commit baseline produces new commits with the edited message. Verify: `cargo t-services -E 'test(/commits_are_kept_in_order|squash_stays_the_default|result_with_no_delegate_commits|fast_forward_onto_an_unmoved_commit_baseline|conflict_in_a_replayed_commit_refuses_everything|merge_commit_in_the_range|commit_msg_hook_sees_every_message|hook_rejects_one_kept_commit|repeated_acceptance_with_kept_commits|interrupted_kept_commit_integration_recovers|fast_forward_keeps_a_message_hook_edit/)'`.
- [x] 1.3 Add the optional `history` property (`"squash"` | `"commits"`) to `accept_delegation_result` (`crates/agent-services/src/tools/builtins/accept_delegation_result.rs`). Update `schema_requires_both_identifiers_and_no_paths` to three properties with two required. Add `invalid_history_value`. Covers isolated-delegation / Invalid history value. Verify: `cargo t-services -E 'test(/accept_delegation_result::/)'`.
- [x] 1.4 Add the keep-commits option to merge:
  - `MergeRequest` and `WorkspaceService::merge_workspace`;
  - `WorktreeOps::merge`;
  - native `/worktree merge --keep-commits` (`crates/agent-worktree/src/lib.rs` parse, help and descriptor in `crates/agent-core/src/slash/builtin.rs`);
  - `querymt/worktree/merge` `keepCommits`;
  - the simple API and Python `merge(keep_commits=...)` with its `.pyi` stub.

  Tests:
  - `merge_keeps_commits_and_skips_the_baseline_commit` (`crates/agent-services/src/worktree/ops_merge_tests.rs`)
  - `equivalent_keep_commits_merge_across_surfaces` (`crates/agent/src/api/agent_tests.rs`, next to `equivalent_merge_across_surfaces`; facade, native and ACP paths)
  - the parse test for `--keep-commits`
  - a Python test in `crates/py/querymt-agent-py/tests/test_worktrees.py`

  Covers git-worktree-workspaces / Merge keeps commits and skips the baseline commit, Equivalent keep-commits merge across surfaces. DEV-9 (arbiter, a): `WorktreeMergeResponse` carries `commits` (oldest first, the last equals `commit`), serialized only when non-empty and filled only for an integrated keep-commits merge; squash, `already_merged` and `no_changes` replies are unchanged. The 1.5 CHANGELOG entry names the new optional `commits` field of the `querymt/worktree/merge` reply. DEV-7 (arbiter): in `crates/qmacp/ext/querymt.toml`, `worktree merge` gains the boolean arg `keep_commits` (param `"keep_commits" = "{keep_commits}"`, the wire field of `WorktreeMergeRequest`), and a new `worktree gc` command (method `_querymt/worktree/gc`, requires `querymt/worktree/gc`, the gc request's fields including the boolean `dry_run`) is added. New test `embedded_worktree_gc_and_keep_commits_map_to_the_wire` in `crates/qmacp/tests/ext.rs` (existing tests are unchanged). `WORKTREE_METHODS` in `crates/agent-kernel/src/control/capabilities_fixtures.rs` gains `"gc"` (11 entries); `fixture_params` gets `"querymt/worktree/gc" => {"session_id":"no-such-session","dry_run":true}`; the doc comment at `crates/agent/tests/it/capabilities_golden.rs:111` says eleven. The baseline JSON fixtures under `crates/agent-kernel/tests/fixtures/capabilities/` are not edited. Verify: `cargo nextest run -p qmacp --test ext` and `cargo t-agent -E 'test(/capabilities_golden/)'`. Verify: `cargo t-services -E 'test(/merge_keeps_commits_and_skips_the_baseline_commit/)'`, `cargo t-worktree -E 'test(/parse/)'` and `cargo t-agent -E 'test(/equivalent_keep_commits_merge_across_surfaces/)'`.
- [x] 1.5 Docs:
  - `docs/docs/agent/worktrees.md`: "Accepting a delegate result" and "Merging a worktree" describe `history` and `--keep-commits`, the hook behaviour (pre-commit once, commit-msg per commit) and `history_not_linear` in the refusal codes table.
  - CHANGELOG Unreleased entry marked **BREAKING** (tool schema).
  - Verify: `rg -n 'history_not_linear|keep-commits' docs/docs/agent/worktrees.md`.
- [x] 1.6 Checks for group 1, in order:
  - `cargo check -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core`
  - `cargo t-services`, `cargo t-worktree`, `cargo t-core`, `cargo t-agent`
  - `cargo fmt -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core -- --check`
  - `cargo cl-services`, `cargo cl-worktree`, `cargo cl-core`

## 2. Collection settings and the integrated test

- [x] 2.1 Add `WorkspaceGcSettings { after_integration: bool, retain_refs_days: u32 }` as `WorkspaceSettings::gc` (`crates/agent-core/src/config/workspace.rs`), with defaults false and 30, `deny_unknown_fields`, the range check 0..=3650 at load, JsonSchema and doc comments. Pass it to `WorkspaceService` (`with_gc_settings`). Add tests `defaults`, `out_of_range_retention_is_rejected` and `gc_accepts_valid_values`, in the config tests, for both `[agent.workspace.gc]` and `[quorum.workspace.gc]`. Covers git-worktree-workspaces / Defaults, Out-of-range retention is rejected. Verify: `cargo t-config -E 'test(/workspace/)'` and `cargo t-core -E 'test(/workspace/)'`. DEV-11 (arbiter, a): the `effective` dump in `crates/agent-config/tests/fixtures/config-all-sections.json` gains `gc: WorkspaceGcSettings { after_integration: false, retain_refs_days: 30 }` after `after_accept: Keep,`; the test code is unchanged. Verify: `cargo t-config -E 'test(/configuration_with_every_section/)'`.
- [x] 2.2 Add `RepositoryOps::contains_result(checkout, baseline, result)` (design D2) to the trait, the gix implementation and the test doubles in `repo_ops.rs`. Tests: `contains_result_true_after_hand_fast_forward`, `contains_result_false_for_unmerged_result`, `contains_result_false_after_revert`. Verify: `cargo t-services -E 'test(/contains_result_/)'`.

## 3. Worktree garbage collection

- [ ] 3.1 Implement `WorktreeOps::gc(host, repository, dry_run) -> GcReport` in a new `crates/agent-services/src/worktree/gc.rs`, following the classification of design D3:
  - reconcile missing checkouts of every non-removed lifecycle (prune the registration, mark `removed`, keep branch and refs);
  - archive and remove integrated or untouched idle workspaces through `run_follow_up`;
  - retry refused removals;
  - keep everything else with a reason code;
  - expire refs of removed workspaces (design D5);
  - support dry run.

  DEV-13 (arbiter, a): when the integration check of one workspace fails (no source checkout found per D2, an unreadable or missing ref or object, a `contains_result` or reachability error), gc does not archive, remove or prune refs for it. The workspace is listed as `kept` with reason `check_failed`, and the error text goes in the entry's optional `detail` field (serialized only when present, part of the typeshare entry type of DEV-8). Collection then continues with the other workspaces. A `removed` workspace whose expiry check fails keeps all its refs and branch and is listed the same way. Dry run reports the same. Test `failed_integration_check_keeps_the_workspace` (3.2, `gc_tests.rs`): with `FailurePoint::ContainsResult` injected on an idle workspace whose result was merged by hand, gc lists it as `kept` with `check_failed` and a non-empty `detail`, changes nothing about it, and still removes a second integrated idle workspace.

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

  Tests: `equivalent_collection_across_surfaces` in `crates/agent/src/api/agent_tests.rs` next to `equivalent_merge_across_surfaces`; `collection_without_a_workspace_service` in `crates/agent/src/runtime_tests/handle/worktree_ops_ext.rs`, driving native `/worktree gc` and `querymt/worktree/gc`; parse tests for `gc` and `gc --dry-run` in `crates/agent-worktree`; a Python test in `test_worktrees.py`. Covers git-worktree-workspaces / Collection without a workspace service, Equivalent collection across surfaces.

  DEV-7 (arbiter): in `crates/qmacp/ext/querymt.toml`, `worktree merge` gains the boolean arg `keep_commits` (param `"keep_commits" = "{keep_commits}"`, the wire field of `WorktreeMergeRequest`), and a new `worktree gc` command (method `_querymt/worktree/gc`, requires `querymt/worktree/gc`, the gc request's fields including the boolean `dry_run`) is added. New test `embedded_worktree_gc_and_keep_commits_map_to_the_wire` in `crates/qmacp/tests/ext.rs` (existing tests are unchanged). `WORKTREE_METHODS` in `crates/agent-kernel/src/control/capabilities_fixtures.rs` gains `"gc"` (11 entries); `fixture_params` gets `"querymt/worktree/gc" => {"session_id":"no-such-session","dry_run":true}`; the doc comment at `crates/agent/tests/it/capabilities_golden.rs:111` says eleven. The baseline JSON fixtures under `crates/agent-kernel/tests/fixtures/capabilities/` are not edited. Verify: `cargo nextest run -p qmacp --test ext` and `cargo t-agent -E 'test(/capabilities_golden/)'`.

  DEV-8 (arbiter, a): `WorktreeGcReport`, its entry type and its action and reason enums are `#[typeshare]` in `crates/agent-services/src/worktree/gc.rs` (the sibling responses stay plain `Serialize`). The 3.6 CHANGELOG entry names the new typeshare types so querymt-desktop regenerates.

  Verify: `cargo t-worktree -E 'test(/parse/)'` and `cargo t-agent -E 'test(/collection_without_a_workspace_service|equivalent_collection_across_surfaces/)'`.
- [ ] 3.4 Run collection after integration (design D6) in `AcceptDelegationResultTool::call` and `WorktreeOps::merge` when `after_integration` is on, adding the summary line to both replies. Tests: `acceptance_collects_a_worktree_merged_by_hand_earlier` and `collection_is_off_by_default`, in the acceptance tests of `crates/agent-services`. Covers git-worktree-workspaces / Acceptance collects a worktree merged by hand earlier, Collection is off by default. Verify: `cargo t-services -E 'test(/acceptance_collects_a_worktree_merged_by_hand_earlier|collection_is_off_by_default/)'`.
- [ ] 3.5 Check the desktop reply view for the new `gc` reply. In `crates/querymt-gpui/src/session/worktree_reply.rs`, the generic reply rendering must show the list. Add `gc_reply_lists_workspaces` there if a case is needed. Verify: `cargo t-gpui -E 'test(/worktree_reply/)'`.
- [ ] 3.6 Docs:
  - `docs/docs/agent/worktrees.md`: a "Cleaning up worktrees" section covering `gc`, its categories as a mermaid flowchart, dry run, reason codes, ref expiry and `after_integration`; the settings block lists `[agent.workspace.gc]`.
  - `docs/docs/agent/configuration.md`: the two keys with defaults and ranges.
  - CHANGELOG Unreleased entry.
  - Verify: `rg -n 'worktree gc|retain_refs_days' docs/docs/agent/worktrees.md docs/docs/agent/configuration.md`.
- [ ] 3.7 Checks for groups 2 and 3, in order:
  - `cargo check -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core -p querymt-agent-config`
  - `cargo t-services`, `cargo t-worktree`, `cargo t-core`, `cargo t-config`, `cargo t-agent`
  - `cargo fmt` for those packages with `-- --check`
  - `cargo cl-services`, `cargo cl-worktree`, `cargo cl-core`, `cargo cl-config`

## 4. Closing delegations left running

- [ ] 4.1 Add a session-scoped extension stage (design D7; no existing stage fits), raised with the session id after `reconcile_orphaned_run` at `crates/agent-kernel/src/session/load_snapshot.rs` (both the full and the windowed path, before the audit view is read) and at `crates/agent-kernel/src/agent/session_materializer.rs` `materialize_session_actor` (before the actor spawns). It is raised regardless of that call's result. It is not raised at cancel (`session_actor.rs`) or at stop of an unloaded session (`session_control.rs`) (DEV-4). Verify: `cargo check -p querymt-agent-kernel --all-targets`.
- [ ] 4.2 Handle the stage in the delegation extension (`crates/agent-delegation`):
  - for each `requested` or `running` delegation of the session, check in-process execution and the child's run lease;
  - for one that nobody runs, apply a compare-and-swap status update to `failed` (`crates/agent-sqlite/src/session/repo_delegation.rs`);
  - emit `delegation_failed` with the exited-process reason and the existing worktree disclosure;
  - skip remote-hosted parents.

  DEV-5 (arbiter, a): the child session id comes from the parent journal's `SessionForked` projection (`delegation_updates_from_events`, `child_session_id`), read only when a `requested` or `running` delegation exists. A delegation with no recorded child is closed unless this process executes it. Known window: a live process between the delegation's status write and `announce_child` (`crates/agent-delegation/src/core.rs:2408`) has no linked child and no held child lease yet, so its delegation is closed; this is recorded in this note and in the 4.4 paragraph.

  Verify: `cargo check -p querymt-agent-delegation --all-targets`.
- [ ] 4.3 Add tests in `crates/agent-delegation`:
  - `running_delegation_of_an_exited_process`
  - `retained_worktree_is_named_on_closure`
  - `delegation_running_in_another_process_is_left_alone` (lease held by a child process, as in the run-lease tests)
  - `closing_is_idempotent` (two loads)
  - `remote_parent_is_not_reconciled`

  Covers agent-delegation / Running delegation of an exited process, Retained worktree is named on closure, Delegation running in another process is left alone, Closing is idempotent, Remote parent is not reconciled. Verify: `cargo t-delegation -E 'test(/running_delegation_of_an_exited_process|retained_worktree_is_named_on_closure|delegation_running_in_another_process_is_left_alone|closing_is_idempotent|remote_parent_is_not_reconciled/)'`.
- [ ] 4.4 Docs: `docs/docs/agent/delegation.md` gains a short "Delegations of an exited process" paragraph, plus a CHANGELOG Unreleased entry. The paragraph states the known window of DEV-5 (a live process between the status write and `announce_child` has no linked child and no held lease, so its delegation is closed). Verify: `rg -n 'exited' docs/docs/agent/delegation.md`.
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
