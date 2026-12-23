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

- [x] 3.1 Implement `WorktreeOps::gc(host, repository, dry_run) -> GcReport` in a new `crates/agent-services/src/worktree/gc.rs`, following the classification of design D3:
  - reconcile missing checkouts of every non-removed lifecycle (prune the registration, mark `removed`, keep branch and refs);
  - archive and remove integrated or untouched idle workspaces through `run_follow_up`;
  - retry refused removals;
  - keep everything else with a reason code;
  - expire refs of removed workspaces (design D5; DEV-12, user decision: expire only when every result is integrated and the branch tip is held, that is reachable from a retained result ref or the source branch, or `contains_result(source, baseline, tip)` is true; otherwise keep all refs and the branch; pass the checked branch tip as the expected id through `delete_refs` `exact`; a moved ref keeps the refs and is reported, not a collection failure);
  - support dry run.

  DEV-13 (arbiter, a): when the integration check of one workspace fails (no source checkout found per D2, an unreadable or missing ref or object, a `contains_result` or reachability error), gc does not archive, remove or prune refs for it. The workspace is listed as `kept` with reason `check_failed`, and the error text goes in the entry's optional `detail` field (serialized only when present, part of the typeshare entry type of DEV-8). Collection then continues with the other workspaces. A `removed` workspace whose expiry check fails keeps all its refs and branch and is listed the same way. Dry run reports the same. Test `failed_integration_check_keeps_the_workspace` (3.2, `gc_tests.rs`): with `FailurePoint::ContainsResult` injected on an idle workspace whose result was merged by hand, gc lists it as `kept` with `check_failed` and a non-empty `detail`, changes nothing about it, and still removes a second integrated idle workspace.

  DEV-16 (arbiter, a): add `#[doc(hidden)] pub async fn gc_routed(&self, host, common_dir, dry_run, others: &[WorktreeOps])` in `gc.rs`; `gc(host, common_dir, dry_run)` calls it with `&[]`, and `gc_for_cwd` gains the same `others: &[WorktreeOps]` parameter. Each record is routed to the one, among `self` and `others`, whose `service().storage_root()` is the longest prefix of `record.checkout_path` (by `Path::starts_with`; `self` wins ties; DEV-19, reviewer: a root that is the checkout's grandparent, the `checkout_path_for` layout, wins over a longer nested prefix; test `nested_storage_root_does_not_take_the_outer_roots_checkouts`; the longest-prefix fallback only considers roots at or above that grandparent, so a nested root alone leaves the checkout `check_failed`, test `nested_storage_root_alone_leaves_the_outer_roots_checkouts`), and `gc_active` and `gc_removed` run through that one, including its `retain_refs_days`. When no root matches: a `removed` record runs through `self`; a `provisioning`/`removing` record is still `kept` with `recovery_needed`; a missing checkout is still reconciled through `self` (no lease protects a missing directory); any other record is `kept` with `check_failed` and the detail `checkout <path> is not under the storage root of any workspace service this collection can use; its activity lease cannot be checked`, with nothing changed. Tests in `gc_tests.rs`: `checkout_under_another_storage_root_is_kept` (gc through a service on root A: an idle, integrated workspace under root B is `kept` `check_failed` and unchanged, and an integrated workspace under A is removed); `collection_takes_the_lease_of_the_root_holding_the_checkout` (`gc_routed` with services on A and B that share the registry: a shared activity lease held under root B on B's checkout gives `kept` `owner_active`, and without it the workspace is removed); `missing_checkout_under_another_root_is_reconciled`. Verify: `cargo t-services -E 'test(/gc_tests::/)'`.

  DEV-18 (arbiter, c): in `allocate.rs`, the inner allocation takes `CheckoutActivityLease::acquire(storage_root, &checkout_path, false)` after `provision` succeeds and before the `Provisioning -> Ready` transition. If that fails, the record is marked failed (`mark_failed`) and the error returned. The lease is returned by a new `allocate_leased(request) -> (WorkspaceRecord, CheckoutActivityLease)`, and `allocate_with` drops it at once, so existing callers behave as today. Add `allocate_for_new_session_leased`, `allocate_for_fork_leased` and `allocate_for_delegation_checked_leased` (service.rs) returning the binding and the lease; the existing functions wrap them and drop the lease, so their signatures and the test callers do not change. The lease is never stored in `WorkspaceBinding`, `DelegationProgress` or any other cloned or long-lived value. Who holds it, and until when: `WorktreePlacement::place_new` sets `placement.lease = Some(Arc::new(lease))` on the `Placement::of_workspace` result. The kernel's new-session path keeps it through `bind_new` and `materialize_session_actor`/`place_loaded` and drops it when that function returns; check that no clone of that `Placement` outlives it. `execute_fork_isolation` and the fork-intent recovery in service.rs (around line 510) hold it until `bind_owner` has returned. In `agent-delegation` `core.rs`, the run keeps it as a local from `allocate_for_delegation_checked_leased` and moves it into `WorkspaceSession`; it is `None` for a handoff. The spawned task in `spawn_workspace_session` drops it explicitly right after `*progress.hold.lock() = hold_delegate_checkout(..)` in the `Ok` arm, and at the end of the `Err` arm, before `_creating` is released. A cancellation that runs `remove_unchanged_workspace` while the run still holds the lease gets `owner_active` and keeps the worktree, as today. Tests: `allocated_unbound_workspace_is_kept_while_leased` (gc_tests.rs): while the lease from `allocate_for_new_session_leased` is held, gc lists the workspace as `kept` `owner_active` and leaves it `ready` with its checkout; after the lease is dropped, gc removes it. `place_new_holds_the_allocation_lease` (agent-worktree `worktree_binding_tests.rs`): while the returned `Placement` lives, an exclusive `CheckoutActivityLease::acquire` on its checkout fails, and after the drop it succeeds. Verify: `cargo t-services -E 'test(/allocated_unbound_workspace_is_kept_while_leased|gc_tests::/)'`, `cargo t-worktree -E 'test(/place_new_holds_the_allocation_lease/)'`, `cargo t-delegation`, `cargo check -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-delegation -p querymt-agent-kernel --all-targets`.

  Verify: `cargo check -p querymt-agent-services --all-targets`.
- [x] 3.2 Add tests in `crates/agent-services/src/worktree/gc_tests.rs`, one per scenario, each on a temporary repository with real worktrees and the in-memory registry. Covers the git-worktree-workspaces scenarios of the same names:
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
  - `branch_commits_beyond_results_keep_the_refs` (DEV-12: a removed workspace older than the retention whose branch holds a commit no result and the source branch contain keeps every ref and the branch)

  DEV-14 (user decision): three more tests, `checked_out_branch_keeps_the_refs`, `orphan_result_ref_is_not_pruned` and `moved_result_ref_is_check_failed`. Expiry deletes only the checked refs by exact name; an orphan ref under `refs/qmt/results/<id>/` with no row stays and is not reported.

  `gc_tests.rs` exists already (3.1 review) with its `TestHost` and `World` and three tests of review fixes: `own_checkout_is_never_the_source_checkout`, `verdict_is_checked_again_under_the_lease`, `checkout_gone_needs_proof`. Add the scenarios above to it.

  Verify: `cargo t-services -E 'test(/gc_tests::/)'`.
- [x] 3.3 Wire the surfaces:
  - native `/worktree gc [--dry-run]` (`NativeCommand::Gc`, parse, help, descriptor, durable reply rendering in `crates/agent-worktree/src/lib.rs`);
  - `querymt/worktree/gc` in the method list, with the typeshare `WorktreeGcReport`;
  - the simple API;
  - Python `worktrees.gc(dry_run=False)` with its `.pyi` stub.

  Tests: `equivalent_collection_across_surfaces` in `crates/agent/src/api/agent_tests.rs` next to `equivalent_merge_across_surfaces`; `collection_without_a_workspace_service` in `crates/agent/src/runtime_tests/handle/worktree_ops_ext.rs`, driving native `/worktree gc` and `querymt/worktree/gc`; parse tests for `gc` and `gc --dry-run` in `crates/agent-worktree`; a Python test in `test_worktrees.py`. Covers git-worktree-workspaces / Collection without a workspace service, Equivalent collection across surfaces.

  DEV-7 (arbiter): in `crates/qmacp/ext/querymt.toml`, `worktree merge` gains the boolean arg `keep_commits` (param `"keep_commits" = "{keep_commits}"`, the wire field of `WorktreeMergeRequest`), and a new `worktree gc` command (method `_querymt/worktree/gc`, requires `querymt/worktree/gc`, the gc request's fields including the boolean `dry_run`) is added. New test `embedded_worktree_gc_and_keep_commits_map_to_the_wire` in `crates/qmacp/tests/ext.rs` (existing tests are unchanged). `WORKTREE_METHODS` in `crates/agent-kernel/src/control/capabilities_fixtures.rs` gains `"gc"` (11 entries); `fixture_params` gets `"querymt/worktree/gc" => {"session_id":"no-such-session","dry_run":true}`; the doc comment at `crates/agent/tests/it/capabilities_golden.rs:111` says eleven. The baseline JSON fixtures under `crates/agent-kernel/tests/fixtures/capabilities/` are not edited. Verify: `cargo nextest run -p qmacp --test ext` and `cargo t-agent -E 'test(/capabilities_golden/)'`.

  DEV-8 (arbiter, a): `WorktreeGcReport`, its entry type and its action and reason enums are `#[typeshare]` in `crates/agent-services/src/worktree/gc.rs` (the sibling responses stay plain `Serialize`). The 3.6 CHANGELOG entry names the new typeshare types so querymt-desktop regenerates.

  DEV-16 (arbiter, a): native `/worktree gc` and `querymt/worktree/gc` (`collect` in `crates/agent-worktree/src/lib.rs`) pass `Self::workspace_services(runtime)`, mapped to `WorktreeOps::new`, as `others` to `gc_for_cwd`. Expose them through `#[doc(hidden)] pub async fn WorktreeExtension::collection_ops(runtime: &AgentRuntime) -> Vec<WorktreeOps>`, which `AgentWorktrees::gc` (`crates/agent/src/api/worktrees.rs`) calls with `self.handle` and passes as `others`. Neither `AgentWorktrees::gc(dry_run)` nor the wire request changes.

  Verify: `cargo t-worktree -E 'test(/parse/)'` and `cargo t-agent -E 'test(/collection_without_a_workspace_service|equivalent_collection_across_surfaces/)'`.
- [x] 3.4 Run collection after integration (design D6) in `AcceptDelegationResultTool::call` and `WorktreeOps::merge` when `after_integration` is on, adding the summary line to both replies. Tests: `acceptance_collects_a_worktree_merged_by_hand_earlier` and `collection_is_off_by_default`, in the acceptance tests of `crates/agent-services`. Covers git-worktree-workspaces / Acceptance collects a worktree merged by hand earlier, Collection is off by default. DEV-16 (arbiter, a): `AcceptDelegationResultTool::call` and `WorktreeOps::merge` call `gc(host, common_dir, false)` (no other services): a workspace whose checkout is under another storage root is counted as `kept` (`check_failed`) on the summary line and left for `/worktree gc`. No signature change. Reviewer addition: `merge_reply_carries_the_collection_summary` in `ops_merge_tests.rs` (the merge reply's `collection` line, absent when off). Verify: `cargo t-services -E 'test(/acceptance_collects_a_worktree_merged_by_hand_earlier|collection_is_off_by_default|merge_reply_carries_the_collection_summary/)'`. DEV-17 (arbiter, a): `collect_after_integration(host, common_dir, integrated: Option<&str>)` skips the record whose id equals `integrated`: it is not listed and not counted. `after_accept` or the merge follow-up alone decide what happens to it, and a later `/worktree gc` collects it. Implement this in a private `gc_excluding(host, common_dir, dry_run, others, skip: Option<&str>)` in `gc.rs` that `gc_routed` calls with `None`, so the signatures of `gc_routed`, `gc` and `gc_for_cwd` stay as they are. `WorktreeOps::merge` passes `Some(record.id.as_str())`. `AcceptDelegationResultTool::call` gets the id from `service.registry().get_workspace_by_delegation(delegation_id)`: `Ok(Some(r))` gives `Some(r.id)`, `Ok(None)` gives `None`, and `Err(err)` gives the line `Collection failed: {err}.` with no collection run. The existing tests only update their calls and keep their assertions. New test `collection_after_acceptance_keeps_the_accepted_worktree` (service.rs acceptance tests): with `after_integration` on and the default `after_accept = "keep"`, after a sibling was merged by hand, the line starts with `Collection: 1 removed,`, the sibling is removed, the accepted worktree's checkout exists and is `ready`, and a following `ops.gc(&host, common_dir, false)` removes it. New test `merge_collection_skips_the_merged_worktree` (ops_merge_tests.rs): with `after_integration` on, a merge without a follow-up returns `collection` = `Collection: 0 removed, 0 reconciled, 0 refs pruned, 0 kept.` and the worktree stays `ready` with its checkout. Verify: `cargo t-services -E 'test(/collection_after_acceptance_keeps_the_accepted_worktree|merge_collection_skips_the_merged_worktree|acceptance_collects_a_worktree_merged_by_hand_earlier|collection_is_off_by_default|merge_reply_carries_the_collection_summary/)'`.
- [x] 3.5 Check the desktop reply view for the new `gc` reply. In `crates/querymt-gpui/src/session/worktree_reply.rs`, the generic reply rendering must show the list. Add `gc_reply_lists_workspaces` there if a case is needed. Verify: `cargo t-gpui -E 'test(/worktree_reply/)'`.
- [x] 3.6 Docs:
  - `docs/docs/agent/worktrees.md`: a "Cleaning up worktrees" section covering `gc`, its categories as a mermaid flowchart, dry run, reason codes, ref expiry and `after_integration`; the settings block lists `[agent.workspace.gc]`. DEV-16 (arbiter, a): state that each workspace is collected through the profile whose storage root holds its checkout, that `/worktree gc` routes across loaded profiles, and that collection after an integration keeps workspaces of other storage roots as `check_failed`. DEV-17: collection after an integration skips the workspace just integrated; earlier integrated workspaces with an idle owner, including ones kept with `after_accept = "keep"`, are collected.
  - `docs/docs/agent/configuration.md`: the two keys with defaults and ranges.
  - CHANGELOG Unreleased entry.
  - Verify: `rg -n 'worktree gc|retain_refs_days' docs/docs/agent/worktrees.md docs/docs/agent/configuration.md`.
- [x] 3.7 Checks for groups 2 and 3, in order:
  - `cargo check -p querymt-agent-services -p querymt-agent-worktree -p querymt-agent-core -p querymt-agent-config`
  - `cargo t-services`, `cargo t-worktree`, `cargo t-core`, `cargo t-config`, `cargo t-agent`
  - `cargo fmt` for those packages with `-- --check`
  - `cargo cl-services`, `cargo cl-worktree`, `cargo cl-core`, `cargo cl-config`

## 4. Closing delegations left running

- [x] 4.1 Add a session-scoped extension stage (design D7; no existing stage fits), raised with the session id after `reconcile_orphaned_run` at `crates/agent-kernel/src/session/load_snapshot.rs` (both the full and the windowed path, before the audit view is read) and at `crates/agent-kernel/src/agent/session_materializer.rs` `materialize_session_actor` (before the actor spawns). It is raised regardless of that call's result. It is not raised at cancel (`session_actor.rs`) or at stop of an unloaded session (`session_control.rs`) (DEV-4). Verify: `cargo check -p querymt-agent-kernel --all-targets`.
- [x] 4.2 Handle the stage in the delegation extension (`crates/agent-delegation`):
  - for each `requested` or `running` delegation of the session, check in-process execution, the delegation's lease, the child's run lease and, for a `requested` one, the parent's run lease;
  - for one that nobody runs, apply a compare-and-swap status update to `failed` (`crates/agent-sqlite/src/session/repo_delegation.rs`);
  - emit `delegation_failed` with the exited-process reason and the existing worktree disclosure;
  - skip remote-hosted parents.

  DEV-5 (arbiter, a): the child session id comes from the parent journal's `SessionForked` projection (`delegation_updates_from_events`, `child_session_id`), read only when a `requested` or `running` delegation exists. A delegation with no recorded child is closed unless this process executes it. Known window: a live process between the delegation's status write and `announce_child` (`crates/agent-delegation/src/core.rs:2408`) has no linked child and no held child lease yet, so its delegation is closed; this is recorded in this note and in the 4.4 paragraph. The window after `accept` is closed by the delegation lease below.

  DEV-31 (user, c): a `requested` delegation is left open while its parent's run lease is held; a run that ends before the claim leaves the old window.

  DEV-33 (user, b): the executing process holds the delegation lease from `accept` to the final status write, checked in addition to the child's lease; this also closes DEV-5's window after `accept`. The listener takes it after the profile binding check, before the claim write (DEV-35), and shutdown releases it only after its own status write.

  Verify: `cargo check -p querymt-agent-delegation --all-targets`.
- [x] 4.3 Add tests in `crates/agent-delegation`:
  - `running_delegation_of_an_exited_process`
  - `retained_worktree_is_named_on_closure`
  - `delegation_running_in_another_process_is_left_alone` (lease held by a child process, as in the run-lease tests)
  - `closing_is_idempotent` (two loads)
  - `remote_parent_is_not_reconciled`
  - `stale_delegation_owning_its_worktree_is_named_on_closure` (added in review: the worktree recorded under the closed delegation itself, no `handoff_from`)
  - `requested_delegation_of_a_live_parent_run_is_left_alone` (DEV-31: a helper process holds the parent's lease; D stays `requested` with no event, and after the helper exits the next load closes it once)
  - `delegation_lease_held_by_another_process_is_left_alone` (DEV-33)
  - `executing_process_holds_the_delegation_lease` (DEV-33)

  Covers agent-delegation / Running delegation of an exited process, Retained worktree is named on closure, Delegation running in another process is left alone, Delegation lease held by another process, Requested delegation of a live parent run is left alone, Closing is idempotent, Remote parent is not reconciled. Verify: `cargo t-delegation -E 'test(/exited_delegation_tests/)'`.
- [x] 4.4 Docs: `docs/docs/agent/delegation.md` gains a short "Delegations of an exited process" paragraph, plus a CHANGELOG Unreleased entry. The paragraph states what stays open: only the time before the request is accepted (DEV-31, c); from `accept` on, the delegation lease covers the run (DEV-33). Verify: `rg -n 'exited' docs/docs/agent/delegation.md`.
- [x] 4.5 Checks for group 4, in order:
  - `cargo check -p querymt-agent-kernel -p querymt-agent-delegation`
  - `cargo t-kernel`, `cargo t-delegation`
  - `cargo fmt -p querymt-agent-kernel -p querymt-agent-delegation -- --check`
  - `cargo cl-kernel`, `cargo cl-delegation`

## 5. Coder-team profile and integration

- [x] 5.1 In `crates/agent/examples/confs/coder_team.toml`, set `[agent.workspace.gc] after_integration = true`. In `crates/agent/examples/prompts/coder_team_orchestrator.md`:
  - tell the orchestrator to pass `history = "commits"` when the coder reports commits that must stay separate (for example a rename-only commit), instead of asking the user to merge them by hand.
  - tell the orchestrator that, with `after_integration` on, every earlier integrated worktree whose owner is idle is removed at the next acceptance or merge, so a worktree it means to continue with `handoff_from` must be continued before another result is accepted.

  Extend `coder_team_profile_loads` (`crates/agent/src/profiles.rs`) to assert `after_integration`. Verify: `cargo t-agent -E 'test(/profiles::/)'`.
- [x] 5.2 Downstream:
  - `cargo tree -i querymt-agent-services --workspace --depth 1`, then the `t-` alias of each listed agent package;
  - `cargo t-agent`, `cargo cl-agent`;
  - `cargo t-gpui --no-run`;
  - the Python tests of `querymt-agent-py` (`PYO3_PYTHON` with Python 3.10 or newer, with the package's documented test command).

  Note (run on the merged state of `bf3ee63c`, `28821841`, `db8f6634`, `20d9ce5e`, clean tree id `31f437ced6cd9dbf68a34a19af2c206bc80e5cfc`; no code changed, nothing failed). Packages listed by `cargo tree -i querymt-agent-services --workspace --depth 1` (normal, build and dev edges): `querymt-agent`, `-acp`, `-config`, `-delegation`, `-dotagents`, `-hooks`, `-kernel`, `-mesh`, `-middleware`, `-providers`, `-skills`, `-worktree`; each has a `t-` alias. Results: `t-acp` 342 passed; `t-config` 274; `t-delegation` 305; `t-dotagents` 238; `t-hooks` 56; `t-kernel` 1405; `t-mesh` 516; `t-middleware` 167; `t-providers` 169; `t-skills` 245; `t-worktree` 41; `t-services` 1242; `t-agent` 841 (all passed, no failures); `cl-agent` clean; `cargo t-gpui --no-run` builds (test binary only; 1904 passed earlier on `db8f6634`, not re-run); Python (`PYO3_PYTHON=/tmp/pyenv/bin/python`, Python 3.13, `maturin develop` in `querymt-py` then `querymt-agent-py`, `QMT_HOME=<tmp> python -m pytest crates/py/querymt-agent-py/tests` as in the README): 22 passed. Also on the merged state: `cargo fmt --all -- --check`, `cl-services`, `cl-delegation`, `cl-kernel` clean; `scripts/check-agent-kernel.py` passed (production lines 49724, budget 49724); `scripts/ci-changes.py check` passed. The Unreleased section of `CHANGELOG.md` holds the entries of both branches once each (keep commits, collection, coder-team profile line, closed delegations). `scripts/arch-boundary.py` was not run (it needs an index built in CI).
- [x] 5.3 Manual check on this repository, recorded in the task note:
  - `/worktree gc --dry-run` lists the leftover `coder-team` worktrees with expected actions; `/worktree gc` removes the integrated ones; `git worktree list` and the `refs/qmt` count drop accordingly.
  - Loading session `01a25d67-ce92-709a-b79f-787b374513c5` closes delegation `01a2812e-d5df-75f3-a42b-709a255d87ec` as `failed`.

  Note (run on a COPY of the database, by user decision, DEV-36; the real `/worktree gc` and the real session load were NOT run, so the counts of `git worktree list` (49 lines) and `refs/qmt` (936 at the dry run, 937 before and after the load; the one ref more than at the dry run appeared between the two runs, and the load did not change the count) did not drop and nothing was removed). Copy: backup of 2026-12-23 08:34 UTC (`.backup`, `integrity_check` ok), cloned with `cp -c` into a scratch directory; all 5 schedules set to `paused` with `next_run_at` NULL (the backup had `failed` 2, `paused` 2, `running` 1), none `armed` or `running`. Binary `target/debug/examples/qmtcode --profile coder-team --db <scratch>/sessions.db --acp`, `OTEL_EXPORTER_OTLP_ENDPOINT=""`, `QMT_PROVIDER_CACHE_DIR=<scratch>/provcache`, no `QMT_HOME`, driven over stdin and stdout; no prompt was sent and no other session was loaded.
  - Dry run (2026-12-23, `_querymt/worktree/gc` with `dry_run: true`, cwd `/Users/wiking/qmt/querymt`): 85 entries. `removed` 10; `reconciled` 40 (27 `ready`, 13 `archived`); `refs_pruned` 3 workspaces with 4 refs; `kept` 32 (`not_integrated` 26, `unpreserved_content` 6, `check_failed` 0). All 10 removals were checked by hand with git: no uncommitted files, no commits beyond the baseline; one of them is the worktree of the run itself, whose activity lock a real collection respects. Real state before and after: `git worktree list` 49 lines, 936 refs under `refs/qmt`, records `ready` 106, `removed` 160, `archived` 23, `failed` 1; unchanged.
  - Code read before the load: loading runs `reconcile_orphaned_run` and `raise_session_reconcile` (`materialize_session_actor`, `load_snapshot.rs`), then `close_exited_delegations`. The load of this session only reads the registry, takes the checkout's activity lease and mutation gate (lock files under `~/.qmt/worktrees`), links its snapshot store to the repository's objects (cache directory), and starts a file watcher; the `coder-team` profile has no hooks and no MCP server, and the load does not resume a run or call a model. It changes no checkout, branch or ref: the real checkout `01a25d67-c9de-76b9-aaa6-f4c515fa1631` (HEAD `d64fc5fb`, clean) and the hash of `git show-ref` were the same before and after.
  - Load result (2026-12-23 08:52 UTC, ACP `session/load` of `01a25d67-ce92-709a-b79f-787b374513c5`, cwd its bound checkout): before, delegation `01a2812e-d5df-75f3-a42b-709a255d87ec` was `running` (created 2026-12-16) with no `delegation_failed` event for it in the parent's journal (2 for other delegations). After the first load it is `failed` (completed 08:52:03) with exactly one `delegation_failed` event (stream_seq 2652807): "The process running this delegation exited before it finished. The isolated workspace 01a28108-4c97-7401-8fef-bc11c16872c5 at /Users/wiking/.qmt/worktrees/f75e5920a7749002/01a28108-4c97-7401-8fef-bc11c16872c5 (branch qmt/workspace/01a28108-4c97-7401-8fef-bc11c16872c5) is retained with all its edits; nothing was integrated and the files remain recoverable. To continue the work in it, delegate again with `handoff_from` = 01a28108-4b0e-707f-962c-bbbbba38c253." The log shows one "closed: the process running it exited" line. A second load in the same process, and a third in a new process, added no event (still 1 for this delegation, 3 for the session) and left the status `failed`. The parent's other open delegations: none. The first and second counts were read after both loads of the first process; the log line shows the close happened once.
  - Cleanup: processes stopped, scratch directory deleted. The real database (`sqlite3 -readonly`) still has the delegation `running`. To do for real later: `/worktree gc`, and open the session in a normal run (not part of this check).
- [x] 5.4 `openspec validate retire-delegate-worktrees --strict`: `Change 'retire-delegate-worktrees' is valid`.
