# Deviations archive

## DEV-2: Result rows without `captured_head` keep no commits
- Ref: design.md D1 step 1; tasks 1.1
- Planned: the commit list runs from the baseline to the result's `captured_head`.
- Implemented: for a retained result whose row has no `captured_head` (rows older than migration 0028), `history = commits` finds no delegate commits and creates the single remainder commit, as `squash` would.
- Why: `review_result` already treats a missing `captured_head` as the baseline; there is nothing to walk.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer (2026-12-23T03:48:18Z). It changes no requirement, API or test; it only affects legacy rows. Recorded as a note on task 1.1.

## DEV-3: Shell-written test literal edits
- Ref: coder rules (no in-place shell edits)
- Planned: edit source with the edit tools only.
- Implemented: one mechanical python replacement added `history`/`keep_commits`/`messages` fields to existing test struct literals (`worktree/service.rs`, `hooks.rs`, `finalize.rs`, `ops_merge_tests.rs`) and removed an unused field in `prepare.rs`. The compiler checked every site.
- Why: many identical literals.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer (2026-12-23T03:48:18Z). Process deviation only: the reviewer read every resulting literal in the diff (Squash / `false` / single message, matching prior behaviour), and the suites pass. No code change is needed.

## DEV-1: Hooks on a fast-forward of kept commits
- Ref: design.md D1 (Hooks, Fast-forward); tasks 1.1; isolated-delegation "Kept commits pass the same protections"
- Planned: message hooks once per planned commit; a fast-forward writes no new objects. D1 does not say what message hooks mean when no commit is written.
- Implemented: `stage` (`finalize.rs`) fast-forwards only when the tree, the message count and every cleaned message come back as planned; otherwise `write_chain`. Test `fast_forward_keeps_a_message_hook_edit`.
- Why: a hook edit must not be dropped silently.
- Decision: arbiter
- Status: resolved
- Decided by: arbiter (applied, reviewer-checked 2026-12-23T04:21:52Z). Ruling (verbatim): RULING DEV-1: (b) Fast-forward only when the tree and the messages come back from the hooks unchanged. In `stage` (`crates/agent-services/src/worktree/finalize.rs:346`), take the `kept_chain` branch only when all three hold: `tree == merged_tree`, the hooks returned as many messages as there are planned commits, and each `clean_message(hooked[i]) == clean_message(planned[i].message)`. In every other case, call `write_chain` (`PlannedCommit.message` exists at `integrate.rs:73`, so this compiles). Also update the `fast_forward_to` doc comment at `finalize.rs:272`. This keeps both D1 rules (message hooks run once per planned commit, and a rejection refuses) and the spec's fast-forward scenario. A hook edit is no longer dropped, and nothing in design.md or the specs changes, because D1 says nothing about this case.

## DEV-4: Where the session-scoped stage is raised
- Ref: tasks 4.1; design.md Context and D7; agent-delegation spec
- Planned: task 4.1 assumed two `reconcile_orphaned_run` call sites.
- Implemented: five call sites exist and no session-scoped stage; the stage is raised at the three the spec names only. Task 4.1 and design.md Context/D7 amended.
- Why: the premise of 4.1 was wrong; the spec decides which sites count.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, reviewer-checked 2026-12-23T04:21:52Z). Ruling (verbatim): RULING DEV-4: (a) The premise is correct. There are five call sites, and none has a session-scoped stage (`agent/execution/stage.rs` holds only execution stages). The spec names exactly three: `load_snapshot.rs:179` and `:268`, and `session_materializer.rs:1605`. Cancel (`session_actor.rs:970`, spawned off the mailbox) and stop of a session that is not loaded (`session_control.rs:599`) are not covered by the spec. Raise the stage at those three sites with the session id, every time, whatever `reconcile_orphaned_run` returned. At the two snapshot sites, raise it before `get_audit_view` / `get_audit_view_metadata`, so the served snapshot already holds the `delegation_failed` event. The handler checks the remote bookmark itself, as `run_reconcile.rs:57` does. The design.md correction is factual only: in Context and D7, replace "its two call sites" with "the two load-snapshot paths and actor materialization".

## DEV-5: Source of the child session id of a delegation
- Ref: tasks 4.2; design.md D7
- Planned: check the child's run lease; the plan did not say where the child session id comes from.
- Implemented: the child id comes from the parent journal's `SessionForked` projection (latest fork wins), read only when a `requested`/`running` delegation exists; no recorded child and not executed here means closed. The known window is recorded in tasks 4.2 and 4.4.
- Why: no other source exists.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, reviewer-checked 2026-12-23T04:21:52Z). Ruling (verbatim): RULING DEV-5: (a) Correction to the premise: the type is `DelegationUpdateNotification` (`crates/agent-protocol-types/src/delegation_update.rs:56`), built by `delegation_updates_from_events` (`crates/agent-services/src/control/delegation_notifications.rs:552`) from `SessionForked { origin: Delegation, fork_point_ref: <delegation id> }`. If a delegation was retried, the latest fork wins. Read the parent's journal only when the store lists a `requested` or `running` delegation for the session. When no child is recorded, the delegation counts as not run unless this process's registry executes it, because no child lease can be held; close it as `failed`. That is the spec's own definition. No other source exists: the child's `sessions` row (`session_materializer.rs:580`) stores the parent and `fork_origin`, but not the delegation id.

## DEV-6: Surface tests of 1.4 and 3.3 live in `crates/agent`
- Ref: tasks 1.4, 3.3, 1.6, 3.7
- Planned: the cross-surface and fail-closed tests in `crates/agent-worktree`.
- Implemented: they live next to their models in `crates/agent`; names unchanged; parse tests stay in `crates/agent-worktree`; Verify lines and 1.6/3.7 gain `cargo t-agent`.
- Why: `crates/agent-worktree` has no harness for either kind of test.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, reviewer-checked 2026-12-23T04:21:52Z). Ruling (verbatim): RULING DEV-6: (a) The premise is correct. The cross-surface model is `equivalent_merge_across_surfaces` (`crates/agent/src/api/agent_tests.rs:3102`, facade, native and ACP), and the fail-closed model is `worktree_operations_fail_closed_without_a_workspace_service` (`crates/agent/src/runtime_tests/handle/worktree_ops_ext.rs:741`). `crates/agent-worktree` has no harness for either. The test names stay the same; only their location and the Verify lines change. The parse tests stay in `crates/agent-worktree`.

## DEV-7: Client manifest and golden lists for the new wire surface
- Ref: tasks 1.4, 3.3
- Planned: the tasks did not name the qmacp manifest or the capability golden lists.
- Implemented: `worktree merge` in `crates/qmacp/ext/querymt.toml` has `keep_commits`, with the keep-commits half of `embedded_worktree_gc_and_keep_commits_map_to_the_wire` (existing qmacp tests unchanged). The `worktree gc` command, `WORKTREE_METHODS` `"gc"` and `fixture_params` belong to 3.3. Kernel JSON fixtures are not edited.
- Why: client mirrors of the method and parameter the spec adds.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended in 1.4 and 3.3, reviewer-checked 2026-12-23T04:21:52Z). Ruling (verbatim): RULING DEV-7: (a), corrected. Update the CLI manifest and the golden lists, but not the kernel fixtures. `crates/agent-kernel/tests/fixtures/capabilities/*-workspace*.json` are frozen baselines from before the split: they list only `handoff` and `merge`, they are written only by the ignored `generate_` tests, and the worktree row is `conditional: true` (`capabilities_ownership.rs:88`). Editing them would be wrong. What must change: `WORKTREE_METHODS` (`crates/agent-kernel/src/control/capabilities_fixtures.rs:226`) gains `"gc"`, because `worktree_methods_are_listed` checks the count. This changes the list the test reads, not the test itself. These are client mirrors of the ACP method and parameter that the spec already adds, so there is no new wire shape.

## DEV-8: `WorktreeGcReport` is defined in `agent-services` with `#[typeshare]`
- Ref: tasks 3.3, 3.6; design.md D3
- Planned: "the typeshare `WorktreeGcReport`", without naming the crate.
- Implemented: plan only (task 3.3 amended); the type is written in 3.1/3.3.
- Why: `agent-services` already depends on `typeshare`; design D3 and the proposal decide this.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, reviewer-checked 2026-12-23T04:21:52Z). Ruling (verbatim): RULING DEV-8: (a) The premise is partly wrong. `agent-services` already depends on `typeshare` (`crates/agent-services/Cargo.toml:28`), even though no source file in it uses the attribute yet, so the annotation compiles where the type is defined. Option (a) is what design D3 and the proposal decide, while (b) would change D3 and would need escalation. Define `WorktreeGcReport` in `crates/agent-services/src/worktree/gc.rs` with `#[typeshare]`, and give the same attribute to its entry type and its action and reason enums. For typeshare, give any `u64`/`usize` field `serialized_as = "number"`, and give non-typeshared field types such as the lifecycle `serialized_as = "string"`. The sibling response types stay as they are.

## DEV-9: Merge reply gains `commits`
- Ref: tasks 1.4; git-worktree-workspaces "Equivalent keep-commits merge across surfaces" (same commit list)
- Planned: the tasks name no reply field for the commit list.
- Implemented: `WorktreeMergeResponse` (`crates/agent-services/src/worktree/ops.rs`) gains `commits: Vec<String>` (oldest first, the last is `commit`), serialized only when non-empty and filled only for an integrated keep-commits merge. A squash merge reply is unchanged.
- Why: the scenario compares "the same commit list" across surfaces, and the reply had no list.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, task 1.4). Ruling (verbatim): RULING DEV-9: (a) Keep `commits` on `WorktreeMergeResponse`, sent only when non-empty and filled only for an integrated keep-commits merge. The approved scenario "Equivalent keep-commits merge across surfaces" says each surface must report "the same commit list", so the reply has to carry one. That rules out (c), which would also change the assertions of `equivalent_keep_commits_merge_across_surfaces` (`crates/agent/src/api/agent_tests.rs:3284-3285`). It also rules out (b), which would change squash replies, which no requirement asks for. The premise checks out: `crates/agent-services/src/worktree/ops.rs:584-587` and `:1633-1635` match the entry, and the new field only adds to the reply. This settles the field the spec left unnamed rather than changing a spec, design decision or existing test.

## DEV-10: Fast-forward reply wording and `fast_forward` flag
- Ref: tasks 1.1/1.2 (reviewer note: the reply said "commit X was created" on a fast-forward)
- Planned: wording fix only.
- Implemented: public `IntegratedCommit.fast_forward` and persisted `IntegrationIntent.fast_forward` (serde default false); `accept_delegation_result` says "branch `B` was moved forward ... none was created". The wording for written commits is unchanged (the desktop parser reads "was created on branch").
- Why: the reply must not claim a creation that did not happen; recovery needs the flag to report the same.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, task 1.1). Ruling (verbatim): RULING DEV-10: (a) Keep `IntegratedCommit.fast_forward`, `IntegrationIntent.fast_forward` (serde default false) and the "moved forward ... none was created" wording. The spec scenario "Fast-forward onto an unmoved commit baseline" and design D1 ("writes no new objects") say no commit is created. Option (b) would make the tool claim a creation that did not happen, against the spec and the planned wording fix. The premises check out. `IntegratedCommit` is only built inside `agent-services` (`finalize.rs:200`, `recover.rs:250`, one test). `IntegrationIntent` is `pub(crate)` (`apply.rs:47`) with `#[serde(default)]`, so older intent files still load. The changed text is a tool reply, not error text, and the non-fast-forward wording the desktop parser reads ("was created on branch") is unchanged (`accept_delegation_result.rs:55-68`). No existing test assertion or name changes.

## DEV-11: Config fixture `config-all-sections.json` gains the `gc` lines
- Ref: tasks 2.1; `crates/agent-config/tests/config_all_sections.rs`, `tests/fixtures/config-all-sections.json`
- Planned: tasks 2.1 add `WorkspaceSettings::gc` and say nothing about this fixture.
- Implemented: the fixture's `effective` list (the `{:#?}` dump of the loaded single-agent config) gains the four lines of `gc: WorkspaceGcSettings { after_integration: false, retain_refs_days: 30 }` after `after_accept: Keep,`. The test code is unchanged.
- Why: the test compares the full Debug output, so any new `WorkspaceSettings` field changes it. The baseline copy under `openspec/changes/split-runtime-into-kernel-and-extensions/baseline/` is not edited.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, task 2.1, reviewer-checked 2026-12-23T04:51:31Z). Ruling (verbatim): RULING DEV-11: (a) Accept the four added `gc` lines in `crates/agent-config/tests/fixtures/config-all-sections.json` (lines 132-135). The test `configuration_with_every_section` compares the full Debug dump, its code and name are unchanged, and the new lines only show the field and defaults that task 2.1 plans. Option (b) would weaken that test's check. The baseline copy under `split-runtime-into-kernel-and-extensions/baseline/` stays unedited.

## DEV-13: Failed integration check during gc
- Ref: design.md D2, D3; tasks 3.1, 3.2. Raised by the orchestrator from the third review's note that `contains_result` can return errors for broken repositories.
- Planned: D3 classifies each workspace by `contains_result`; neither D2 nor D3 names what gc does when that check fails.
- Implemented: plan only (task 3.1 amended); gc is written in 3.1/3.2.
- Why: `contains_result_blocking` (`prepare.rs:48-58`) maps a refusal to `false` but returns real failures as errors, and the spec names no reason code for them.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter (plan amended, task 3.1, reviewer-checked 2026-12-23T04:51:31Z). Ruling (verbatim): RULING DEV-13: (a) The premise is correct: `contains_result_blocking` (`prepare.rs:48-58`) maps a refusal to `false` but returns real failures as errors, and the spec names no reason code for that case. Option (b) would wrongly say the work is known to be unintegrated, and (c) goes against "reports every workspace". The reason set is open in the spec (refusal codes pass through), and the typeshare enum from DEV-8 does not exist yet, so adding `check_failed` defines a new type and changes no existing wire shape.
