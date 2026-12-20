# Baseline

## Setup (task 1.1)

- Freeze of the runtime-side paths on `dev` confirmed announced by the user on 2026-12-18.
- `git fetch origin`; `git rev-parse origin/dev` = `4767bd2ef` (`chore(llama-cpp): update llama.cpp to b13435 (#1398)`).
- Integration checkout: worktree `/Users/wiking/qmt/querymt-merge` on `refact/agent-runtime-ext` at `337d267b3` (the branch head `ab69d353f` plus the commit that adds this change). The main checkout `/Users/wiking/qmt/querymt` was moved to `dev` (fast-forwarded to `4767bd2ef`) so that the branch could be checked out here (user's choice).
- `git status --short` in the checkout: empty.
- Tools: git 2.54.0, mergiraf 0.20.0, cargo-nextest 0.9.136, cargo-hakari 0.9.39, typeshare 1.13.4, ast-grep 0.51.4, rust-analyzer 1.100.1 (all from `~/.cargo/bin`).

## Wrapper check (task 1.2)

- `tools/gm config --get merge.conflictStyle` prints `zdiff3`; `git config --get merge.conflictStyle` prints nothing.
- `tools/gm merge-tree --write-tree --name-only -X find-renames=30 origin/dev HEAD` (`origin/dev` = `4767bd2ef`, `HEAD` = `337d267b3`):
  - with the mergiraf driver: **26** conflicted files;
  - without it (`GM_NO_MERGIRAF=1`, which drops the two mergiraf settings and `core.attributesFile`): **32**.
- Merged clean only with mergiraf (7): `crates/agent-acp/src/stdio.rs`, `crates/agent-kernel/src/agent/{agent_config.rs,execution/stage.rs,execution_tests.rs,handle/utils.rs}`, `crates/agent-kernel/src/middleware/middleware_driver.rs`, `crates/agent-kernel/src/session/mod.rs`. Matches design D2.
- Conflicted only with mergiraf (1): `crates/agent-services/src/tools/context_impl.rs`, which plain git merges clean. It is the `ToolContext` implementation (design D7, stage 5) and is resolved by hand there; if mergiraf's conflict there is noise, that stage uses `mergiraf solve` or the D2 fallback for this file.

## Name list at the branch head (task 1.3)

- `tools/nextest-names.sh` at `337d267b3` (code identical to `ab69d353f`): 19 aliases (`t-agent` ... `t-config`, `t-gpui` skipped), exit 0, **6957** lines, equal to the 6957 of task 10.5 of the split change (19-alias set). 8 m 49 s, first build of this worktree (sccache on).
- Saved as `records/branch-head-nextest-names.txt`.

## Kernel check at the branch head (task 1.5)

`python3 scripts/check-agent-kernel.py` at `8b1dba2cc` (kernel code identical to `ab69d353f`), exit 0:

```
agent kernel check passed: 144 files, 48259 production lines (budget 48259), 2190 public items
references from the kernel list into the ACP package: 0; acp/mod.rs exception (declarations and re-exports of moving modules, gone in 9.3): 0 lines
test-support items (list agent-kernel-test-support.txt): single items 31, macro entries 29, fixture modules 65, gated test files 42; total 167 (allowance 167)
test support that stays in the kernel (not in production_lines): 6300 lines in 4 entries
```

| Figure | Value |
|---|---|
| files | 144 |
| production lines | 48259 (budget 48259) |
| public items | 2190 |
| test-support items | 167 (allowance 167): single items 31, macro entries 29, fixture modules 65, gated test files 42 |
| references into the ACP package | 0 |

## `dev` names missing at the branch head (task 1.5)

`LC_ALL=C comm -23 oracle/dev-nextest-names.txt records/branch-head-nextest-names.txt`: **118** names. 11 of them are `oracle/allowed-missing.txt` exactly. The other **107** are the list the six stages must bring in (at the end only `allowed-missing.txt` may be left, plus renames named in a stage record).

Each of the 107 is a `fn` that `dev` added between `cdf36c9d1` and `4767bd2ef` (checked against the added `fn` lines of `git diff cdf36c9d1 4767bd2ef -- 'crates/agent*' crates/querymt-remote`; none is an older name). The file that holds each on `dev`: 93 in `crates/agent-runtime`, 14 in `crates/agent-services`. No name is duplicated in the list.

| Name | File on `dev` |
|---|---|
| `a_cap_that_fills_the_window_leaves_no_prompt_target` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_first_request_is_all_estimate` | `crates/agent-runtime/src/session/context_budget.rs` |
| `a_handoff_of_a_shortened_summary_names_the_source_and_the_operator` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_history_that_cannot_be_shortened_is_sent_once` | `crates/agent-runtime/src/session/compaction.rs` |
| `a_history_that_fits_is_sent_whole` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_huge_cap_does_not_empty_the_ceiling` | `crates/agent-runtime/src/session/context_budget.rs` |
| `a_late_steer_is_the_next_turn_ahead_of_queued_input` | `crates/agent-runtime/src/agent/session_actor.rs` |
| `a_later_request_estimates_only_what_was_appended` | `crates/agent-runtime/src/session/context_budget.rs` |
| `a_peer_cannot_withdraw_the_owners_steer` | `crates/agent-runtime/src/agent/session_actor.rs` |
| `a_prompt_that_fills_the_window_leaves_no_reply` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_provider_without_a_per_request_cap_gets_its_whole_configured_cap_reserved` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_push_racing_the_final_close_is_never_lost` | `crates/agent-runtime/src/agent/turn_control.rs` |
| `a_refusal_after_an_earlier_attempts_output_is_terminal` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_refusal_after_attempts_without_output_is_compacted` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_refusal_after_response_metadata_is_compacted` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_refusal_mid_stream_before_output_is_compacted` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_replacement_setup_refusal_after_earlier_output_is_terminal` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_request_refused_as_too_long_is_compacted_and_retried_once` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_request_refused_as_too_long_is_never_sent_twice` | `crates/agent-runtime/src/session/compaction.rs` |
| `a_request_refused_as_too_long_is_sent_again_smaller` | `crates/agent-runtime/src/session/compaction.rs` |
| `a_request_that_shrank_is_estimated_whole` | `crates/agent-runtime/src/session/context_budget.rs` |
| `a_reservation_that_cannot_be_fitted_still_counts` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `a_single_exchange_is_never_dropped` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_small_window_keeps_no_floor` | `crates/agent-runtime/src/session/context_budget.rs` |
| `a_small_window_keeps_room_for_the_history` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `a_steer_during_the_run_end_wait_is_accepted_and_applied` | `crates/agent-runtime/src/agent/execution_tests.rs` |
| `a_steer_refused_by_a_closed_inbox_is_queued_first` | `crates/agent-runtime/src/agent/session_actor.rs` |
| `a_stuck_read_is_reported_and_left_running` | `crates/agent-runtime/src/auth/service/account.rs` |
| `a_summary_of_a_shortened_history_carries_a_coverage_note` | `crates/agent-runtime/src/session/compaction.rs` |
| `a_typed_answer_to_a_multiple_choice_question_is_kept` | `crates/agent-services/src/tools/builtins/question.rs` |
| `a_zero_fallback_window_is_no_limit` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `accepted_answers_map_to_the_result_in_question_order` | `crates/agent-services/src/tools/builtins/question.rs` |
| `an_incomplete_accepted_form_is_an_error` | `crates/agent-services/src/tools/builtins/question.rs` |
| `an_overflow_raises_the_margin_within_its_range` | `crates/agent-runtime/src/session/context_budget.rs` |
| `answers_are_read_per_question_and_a_missing_one_is_an_error` | `crates/agent-services/src/tools/context_impl.rs` |
| `answers_to_several_questions_are_recorded_in_order` | `crates/agent-runtime/src/agent/execution/tool_calls.rs` |
| `asking_without_a_channel_fails_clearly` | `crates/agent-services/src/tools/context_impl.rs` |
| `builtin_question_form_accepts_custom_answers_for_every_question` | `crates/agent-runtime/src/elicitation.rs` |
| `calibrated_margin_moves_the_compaction_point` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `calibration_comes_down_slowly` | `crates/agent-runtime/src/session/context_budget.rs` |
| `calibration_ignores_small_or_empty_samples` | `crates/agent-runtime/src/session/context_budget.rs` |
| `calibration_is_clamped_to_its_range` | `crates/agent-runtime/src/session/context_budget.rs` |
| `calibration_learns_an_underestimate_at_once` | `crates/agent-runtime/src/session/context_budget.rs` |
| `ceiling_always_leaves_the_minimum_reply` | `crates/agent-runtime/src/session/context_budget.rs` |
| `ceiling_is_the_percentage_when_that_leaves_the_reservation` | `crates/agent-runtime/src/session/context_budget.rs` |
| `ceiling_keeps_a_reservation_that_cannot_be_fitted` | `crates/agent-runtime/src/session/context_budget.rs` |
| `ceiling_leaves_the_reservation_even_at_a_high_percentage` | `crates/agent-runtime/src/session/context_budget.rs` |
| `ceiling_without_a_policy_only_keeps_the_minimum_reply` | `crates/agent-runtime/src/session/context_budget.rs` |
| `clip_keeps_head_and_tail` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `clip_leaves_short_text_and_respects_char_boundaries` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `close_if_empty_closes_only_an_empty_inbox` | `crates/agent-runtime/src/agent/turn_control.rs` |
| `context_policy_carries_the_compaction_threshold` | `crates/agent-runtime/src/middleware/context.rs` |
| `context_policy_has_no_threshold_when_auto_compaction_is_off` | `crates/agent-runtime/src/middleware/context.rs` |
| `context_policy_uses_the_fallback_for_a_manual_source_without_a_limit` | `crates/agent-runtime/src/middleware/context.rs` |
| `declining_or_cancelling_the_form_fails_the_tool` | `crates/agent-services/src/tools/builtins/question.rs` |
| `discard_withdraws_a_pending_steer_until_the_run_takes_it` | `crates/agent-runtime/src/agent/session_actor.rs` |
| `exchanges_held_as_plain_text_user_turns_are_dropped_too` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `first_load_and_resume_discover_the_listed_owner` | `crates/agent-runtime/src/agent/handle/remote_connect.rs` |
| `first_load_distinguishes_lookup_timeout_from_an_unknown_id` | `crates/agent-runtime/src/agent/handle/remote_connect.rs` |
| `first_load_reports_an_unreachable_listed_owner_without_bookmarking_it` | `crates/agent-runtime/src/agent/handle/remote_connect.rs` |
| `fit_output_leaves_a_cap_that_fits` | `crates/agent-runtime/src/session/context_budget.rs` |
| `fit_output_lowers_the_cap_to_the_room_left` | `crates/agent-runtime/src/session/context_budget.rs` |
| `fit_output_never_exceeds_the_room_left` | `crates/agent-runtime/src/session/context_budget.rs` |
| `fitted_reply_respects_the_models_output_limit` | `crates/agent-runtime/src/session/compaction.rs` |
| `fitted_request_is_shortened_to_leave_room_for_the_reply` | `crates/agent-runtime/src/session/compaction.rs` |
| `fitted_request_sets_no_cap_for_a_provider_without_per_request_caps` | `crates/agent-runtime/src/session/compaction.rs` |
| `fitted_request_that_already_fits_is_sent_whole` | `crates/agent-runtime/src/session/compaction.rs` |
| `front_queued_inputs_replay_in_queue_order` | `crates/agent-services/src/session/history_window.rs` |
| `headroom_gives_up_at_most_a_quarter_to_the_reservation` | `crates/agent-runtime/src/session/context_budget.rs` |
| `headroom_is_the_reservation_but_at_least_the_floor` | `crates/agent-runtime/src/session/context_budget.rs` |
| `known_output_cap_is_lowered_to_the_room_left` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `local_session_wins_over_a_listed_owner_but_not_over_a_bookmark` | `crates/agent-runtime/src/agent/handle/remote_connect.rs` |
| `long_tool_outputs_are_cut_first` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `margin_is_the_minimum_until_a_request_is_seen` | `crates/agent-runtime/src/session/context_budget.rs` |
| `multi_question_forms_of_other_sources_keep_strict_options` | `crates/agent-runtime/src/elicitation.rs` |
| `no_exchange_starts_while_a_tool_call_awaits_its_result` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `oldest_exchanges_go_whole_and_the_newest_stays` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `only_a_shortened_history_gets_a_coverage_note` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `only_question_forms_record_a_selection` | `crates/agent-runtime/src/agent/execution/tool_calls.rs` |
| `other_failures_are_not_answered_with_a_smaller_request` | `crates/agent-runtime/src/session/compaction.rs` |
| `other_failures_do_not_spend_the_overflow_recovery` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `output_options_are_empty_for_a_provider_without_a_per_request_cap` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `output_options_cap_the_reply_and_fit_it_to_the_room` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `output_options_respect_the_models_own_limit` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `outputs_are_omitted_when_cutting_is_not_enough` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `prompt_tokens_include_cache_read_and_cached_tokens_report_it` | `crates/agent-services/src/export/atif.rs` |
| `request_is_sent_when_the_run_cannot_compact` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `request_past_the_ceiling_by_what_was_appended_is_compacted_first` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `request_under_the_ceiling_is_sent` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `response_metadata_does_not_commit_output_but_structured_content_does` | `crates/agent-runtime/src/agent/execution/llm_retry.rs` |
| `several_questions_are_asked_as_one_form_with_ordered_properties` | `crates/agent-services/src/tools/builtins/question.rs` |
| `several_questions_make_one_schema_with_ordered_required_properties` | `crates/agent-services/src/tools/context_impl.rs` |
| `stop_hook_continuation_survives_a_compaction_caused_by_reply_usage` | `crates/agent-runtime/src/agent/history_consistency_tests.rs` |
| `summary_room_keeps_the_minimum_reply_on_a_tiny_window` | `crates/agent-runtime/src/session/context_budget.rs` |
| `summary_room_never_empties_a_small_window` | `crates/agent-runtime/src/session/context_budget.rs` |
| `summary_room_reserves_the_output_budget_up_to_the_floor` | `crates/agent-runtime/src/session/context_budget.rs` |
| `test_on_step_start_never_stops_for_compaction` | `crates/agent-runtime/src/middleware/context.rs` |
| `the_acceptance_preview_lists_the_result_and_changes_nothing` | `crates/agent-services/src/worktree/service.rs` |
| `the_demo_profile_loads` | `crates/agent-runtime/src/config/tests.rs` |
| `the_failed_requests_of_the_recorded_session_all_compact_first` | `crates/agent-runtime/src/session/context_budget.rs` |
| `the_prompt_target_leaves_room_for_the_reply` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `the_prompt_target_reserves_only_the_models_output_limit` | `crates/agent-runtime/src/session/summary_fit.rs` |
| `token_totals_saturate_instead_of_overflowing` | `crates/agent-services/src/export/atif.rs` |
| `too_few_answers_are_an_error_not_a_shorter_result` | `crates/agent-services/src/tools/builtins/question.rs` |
| `unknown_output_cap_is_left_to_the_provider` | `crates/agent-runtime/src/agent/execution/transitions.rs` |
| `withdrawing_a_steer_competes_with_the_run_taking_it` | `crates/agent-runtime/src/agent/turn_control.rs` |
| `without_a_question_channel_the_tool_fails_clearly` | `crates/agent-services/src/tools/builtins/question.rs` |

## Baseline CI (task 1.6)

`gh` resolves this checkout to the `upstream` remote (`graniet/llm`) because no default repository is set; `gh repo set-default` would write git configuration shared by all worktrees (design D2), so every `gh` call of this change passes `-R querymt/querymt`.

Dispatched on 2026-12-18 with `gh workflow run <file> -R querymt/querymt --ref refact/agent-runtime-ext`, on the remote branch head `ab69d353f` (the same code as the checkout; the two local commits add only this change's files):

| Workflow | Run | Conclusion | Jobs |
|---|---|---|---|
| `lint.yml` (Lint) | [50339036052](https://github.com/querymt/querymt/actions/runs/50339036052) | **success** | Check formatting success; Verify workspace-hack success |
| `test-agent.yml` (Test Agent) | [50339031657](https://github.com/querymt/querymt/actions/runs/50339031657) | **failure** | Detect success; Clippy success; Standalone (upper) success; Standalone (lower) success; **Tests failure** |

**`detect` on a dispatch run (design, Open Questions): it selects packages.** paths-filter logged "Changes will be detected between dev and refact/agent-runtime-ext", 1279 changed files; every filter is true except `index` and `sqlite` (`shared` is true). The kernel check ran in `detect` and passed with the local figures (144 files, 48259 lines, 2190 public items, 167 test-support items). So the dispatch runs after each stage are a real baseline, not empty.

**The one failing job, Tests: known, not fixed before group 2.**
- Nextest: `6977 tests run: 6977 passed, 29 skipped`; `cargo test --doc`: all `ok`.
- The failing step is the repository-knowledge check (`repository_knowledge --root . check`, the example of `crates/agent`), exit 1 with **29 findings**, all warnings: 8 `evidence_changed`, 21 `evidence_unverified`, in `crates/agent/knowledge/profiles.md` (10), `crates/agent-services/knowledge/sessions.md` (8), `crates/agent-services/knowledge/tools.md` (6), `crates/agent-knowledge/knowledge/repository-knowledge.md` (5). The list is `records/baseline-knowledge-findings.txt`.
- The same command run locally at `8b1dba2cc` (`cargo run -p querymt-agent --example repository_knowledge --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote -- --root . check`) prints the identical 29 lines (`diff` empty) and exits 1.
- Reason it stays: this is the state the split change recorded (DEV-251: "29 lines (exit 1 as before, the known findings only)"). The fix is the re-acknowledgement of the knowledge evidence, the last step of the split change, which by design follows this change because no code change may come after it (proposal, Non-goals). Fixing it now would be undone by the merges.
- How the stage runs are compared: Tests may fail only on this step, and only with findings in notes the stage touches (the merges edit `sessions.md`, `tools.md`, `execution.md` and `README.md` of the kernel); every other step must pass.
