# Hook tests outside `hooks/` (task 7.1b step 1)

Classification of every test that builds an active hook engine outside `hooks/`, K / E / X as defined in 7.1b point 1.

**How it was made.** The tests were found by running `cargo t-runtime`, `cargo t-mesh` and `cargo t-agent` once with a temporary probe in `Hooks::new` that wrote the name of the running test when the config was active (`is_active()`), then reverted (the probe is not in any commit). This finds tests that reach `Hooks::new` through a helper, which a text search does not. The class of each test is the coder's reading of its name, its configuration and the flags of its body (`timeout_sec`, `spawn`, `gate`, `sleep`, stdin capture, `env`); the bodies of the K tests were not all read to the last assertion, so the E assertions inside K tests (point 3: the engine's JSON) are found one file at a time during migration and moved to E tests then. **Provisional until the user's review of the counts.** (Checked and corrected by the review of 2026-12-11, below the table; four files are migrated since: see tasks.md 7.1b.)

Reading rule: K when the test's subject is what the kernel does with an outcome (block, ask, replaced input, added context, stop or continue, replaced messages, a refusal by a predicate), even when the outcome is produced by a command hook and the test asserts what the hook received (point 3 rewrites those against the typed request). X when the subject needs the real process of a command hook together with a turn: a hook that fails to spawn, a hook process that gates the run in time, and the handle-level tests that run a real hook through `LocalAgentHandle` in `querymt-agent`. E: no whole test is E; the engine's own tests are in `hooks/tests.rs`. The engine-JSON assertions inside K tests are listed at migration.


| file | K | E | X | total |
|---|---|---|---|---|
| `agent-mesh/src/delegation_loop_mesh_tests.rs` | 2 | 0 | 0 | 2 |
| `agent-mesh/src/handle_mesh_tests.rs` | 2 | 0 | 0 | 2 |
| `agent-mesh/src/tool_calls_mesh_tests.rs` | 1 | 0 | 0 | 1 |
| `agent-runtime/src/agent/execution/maintenance.rs` | 30 | 0 | 0 | 30 |
| `agent-runtime/src/agent/execution/tool_calls.rs` | 17 | 0 | 1 | 18 |
| `agent-runtime/src/agent/execution/transitions.rs` | 7 | 0 | 0 | 7 |
| `agent-runtime/src/agent/execution_tests.rs` | 14 | 0 | 0 | 14 |
| `agent-runtime/src/agent/handle/mcp_resume_tests.rs` | 1 | 0 | 0 | 1 |
| `agent-runtime/src/agent/history_consistency_tests.rs` | 10 | 0 | 1 | 11 |
| `agent-runtime/src/agent/session_actor.rs` | 4 | 0 | 0 | 4 |
| `agent-runtime/src/agent/session_materializer.rs` | 1 | 0 | 0 | 1 |
| `agent-runtime/src/delegation/handoff_tests.rs` | 3 | 0 | 3 | 6 |
| `agent-runtime/src/delegation/root_tests.rs` | 1 | 0 | 0 | 1 |
| `agent/src/runtime_tests/handle/worktree_ops_ext.rs` | 0 | 0 | 6 | 6 |
| total | 93 | 0 | 11 | 104 |

**X = 11, not above 15: the stop condition of point 1 is not met.** (Coder: K 95, X 9. Corrected by the review: the two `handoff_tests.rs` tests that use `DelegateBehavior::SessionStartGate` hold the delegate's session creation open with the same file-gate hook process as `handoff_waits_for_a_finishing_delegation` (`test_utils/delegation.rs` `file_gate_command`), so by the reading rule above they are X like it.)

**Review check of the classification (2026-12-11).** Read, beyond names and flags: the K tests whose hook has a process side effect (`execution_tests.rs` `pre_tool_hooks`/`probe_hook`/`redirect_hook`: a marker file the hook checks and a log it appends, which an in-process handler can do equally; `tool_calls.rs` stdin log of `hook_receives_canonical_names_and_runs_exactly_once`; `tool_calls_mesh_tests.rs` `hook_inputs()`; `session_actor.rs` capturing commands; `SessionStartHookFails`, a hook that fails, which a handler returning a `StageError` reproduces), and every command of the files not yet migrated for a timeout, an exit code, a `sleep` or a gate. Only the file gates and the spawn failure need the process. E = 0 as whole tests holds: outside `hooks/tests.rs` no test is about the matcher, the stdin encoding, output parsing, a timeout or an exit code as such; the engine-JSON assertions found inside K tests so far (maintenance stdin keys, `<hook-context event=context`) have E homes in `hooks/tests.rs`. Note for the migration: the X class here is the conservative reading; a gate is also expressible by an async in-process handler, so a gate test may still become K at migration if the scripted handler grows an async answer (recorded then).

## Tests per file

### `agent-mesh/src/delegation_loop_mesh_tests.rs`

- K `peer_delegation_is_refused_when_the_member_runs_hooks`
- K `peer_delegation_is_refused_when_the_root_runs_hooks`

### `agent-mesh/src/handle_mesh_tests.rs`

- K `confined_delegation_session_is_refused_while_owner_hooks_are_enabled`
- K `restricted_prompt_turn_is_refused_while_owner_hooks_are_enabled`

### `agent-mesh/src/tool_calls_mesh_tests.rs`

- K `downgraded_full_peer_cannot_dispatch_prepared_tool_or_run_a_new_hook`

### `agent-runtime/src/agent/execution/maintenance.rs`

- K `a_compaction_provider_needs_a_model`
- K `a_hook_summary_builds_no_provider_and_is_marked_as_the_hooks`
- K `a_notice_already_queued_is_not_queued_twice`
- K `automatic_compaction_carries_no_record`
- K `blank_custom_summary_fails_without_provider_fallback_or_post_hook_rescue`
- K `changed_and_removed_documents_are_not_resurrected_from_old_payloads`
- K `compaction_drops_a_tool_baseline_the_history_no_longer_holds`
- K `compaction_figure_equals_the_request_estimate`
- K `compaction_figure_leaves_out_tool_records_for_a_provider_without_tool_updates`
- K `compaction_redelivers_recent_cards_under_the_new_epoch_from_current_sources`
- K `compaction_start_counts_stored_notices`
- K `hook_provided_summary_dispatches_nothing_and_charges_nothing`
- K `hook_summary_is_stored_when_the_session_provider_cannot_be_built`
- K `manual_compaction_carries_its_instructions`
- K `manual_compaction_stores_no_continuation`
- K `mode_reminder_is_not_duplicated`
- K `notices_after_restored_cards_survive_a_second_compaction`
- K `only_index_calls_that_received_a_native_card_are_re_evaluated`
- K `repository_cards_and_continuation_after_an_automatic_compaction`
- K `restore_counts_only_native_cards_and_reads_history_once`
- K `restored_cards_after_a_manual_compaction`
- K `restored_cards_are_committed_with_the_boundary_not_the_queue`
- K `retained_cards_are_not_duplicated_by_a_second_evaluation`
- K `run_ai_compaction_carries_a_stored_stop_hook_reason`
- K `the_hooks_name_the_compaction_model`
- K `the_hooks_name_the_compaction_provider_and_model`
- K `the_hooks_name_the_session_model_without_a_policy`
- K `tool_change_definitions_are_counted`
- K `valid_custom_summary_is_stored_and_emitted_as_success`
- K `without_repository_knowledge_compaction_adds_no_context`

### `agent-runtime/src/agent/execution/tool_calls.rs`

- K `a_nested_unrepaired_string_is_validation_not_invalid_input`
- K `conflict_inside_hook_replacement_rejects_without_invoking_the_tool`
- K `conflicting_spellings_reject_before_hooks_and_tool`
- X `genai_pre_tool_hook_spawn_failure_is_not_tool_execution`
- K `genai_rejected_tools_are_distinguished_from_execution`
- K `genai_skill_identity_is_verified_after_hooks_on_the_existing_tool_span`
- K `genai_tool_status_uses_execution_truth_not_post_hook_projection`
- K `hook_ask_requires_confirmation_before_the_tool_runs`
- K `hook_block_rejects_the_call_without_invoking_the_tool`
- K `hook_receives_canonical_names_and_runs_exactly_once`
- K `hook_replacement_is_normalised_without_rerunning_the_hook`
- K `hook_replacement_repairs_count_once_and_canonical_replacement_adds_none`
- K `malformed_outer_json_is_rejected_before_hooks_and_tool`
- K `non_object_outer_arguments_are_rejected`
- K `permission_request_hook_decision_skips_prompt`
- K `pre_tool_use_allow_skips_the_tool_declared_approval`
- K `provider_marker_overrides_valid_syntax`
- K `validation_failure_runs_the_hook_once_and_never_the_tool`

### `agent-runtime/src/agent/execution/transitions.rs`

- K `context_after_a_tool_batch_leaves_the_tool_result_message_unchanged`
- K `context_hook_contribution_is_request_scoped`
- K `context_hook_sees_durable_history_only`
- K `context_hooks_see_the_reported_window`
- K `genai_compacted_requires_retained_typed_effective_summary`
- K `objective_and_hook_text_share_one_message_objective_first`
- K `read_only_tool_call_resolves_the_snapshot_first_when_hooks_are_active`

### `agent-runtime/src/agent/execution_tests.rs`

- K `a_redacting_post_tool_hook_prevents_enrichment`
- K `a_suppressing_post_tool_hook_prevents_enrichment`
- K `cancellation_leaves_later_calls_unprepared_with_ordered_results`
- K `clarification_skips_later_calls_without_running_their_hooks`
- K `deny_guard_inspects_hook_redirected_targets`
- K `durable_prefix_is_stable_after_a_reload`
- K `hook_redirected_disjoint_writes_never_run_concurrently`
- K `hooks_of_calls_after_a_stateful_barrier_observe_its_effects`
- K `native_delivery_composes_with_another_hook_without_touching_output_policy`
- K `raw_arguments_stay_in_history_while_execution_uses_effective_arguments`
- K `stop_hook_can_continue_after_unrecovered_token_limit_stop`
- K `stop_hook_continuations_follow_configured_cap`
- K `stop_hook_continues_once_by_default`
- K `stop_hook_is_advisory_when_cap_is_zero`

### `agent-runtime/src/agent/handle/mcp_resume_tests.rs`

- K `no_hook_runs_for_a_server_change`

### `agent-runtime/src/agent/history_consistency_tests.rs`

- K `baseline_compacted_away_is_stored_again`
- K `context_hook_that_ends_the_request_on_an_assistant_message`
- K `continuation_and_mode_reminder_share_one_message`
- K `continuation_notice_after_automatic_compaction`
- K `mode_reminder_compacted_away_is_stored_again`
- K `request_after_a_mid_run_compaction_matches_a_reload`
- K `request_after_automatic_compaction_ends_with_a_user_turn`
- X `restored_cards_survive_a_run_that_ends_before_its_next_request`
- K `same_request_shape_for_every_provider`
- K `stop_hook_continuation_survives_a_compaction_after_notices_are_stored`
- K `stop_hook_continuation_survives_a_compaction_before_notices_are_stored`

### `agent-runtime/src/agent/session_actor.rs`

- K `compact_blocked_by_a_hook_replies`
- K `hook_fired_inside_a_run_gets_the_runs_id`
- K `native_compact_hook_gets_that_prompts_run_id`
- K `run_events_hooks_and_snapshot_records_share_the_run_id`

### `agent-runtime/src/agent/session_materializer.rs`

- K `restricted_cold_resume_is_unsupported_when_owner_hooks_are_enabled`

### `agent-runtime/src/delegation/handoff_tests.rs`

- X `a_fresh_delegation_cut_off_during_session_creation_is_cleaned_up` (review: K -> X, `SessionStartGate`)
- X `a_handoff_cut_off_during_session_creation_leaves_a_usable_worktree` (review: K -> X, `SessionStartGate`)
- K `delegate_successor_fails_after_its_actor_started`
- K `failure_report_follows_the_worktrees_actual_state`
- K `handoff_is_disclosed_to_the_caller_and_hooks`
- X `handoff_waits_for_a_finishing_delegation`

### `agent-runtime/src/delegation/root_tests.rs`

- K `a_blocking_hook_blocks_the_prompt_of_a_root_built_by_build_root`

### `agent/src/runtime_tests/handle/worktree_ops_ext.rs`

- X `handoff_right_after_a_compaction`
- X `handoff_summary_blocked_by_a_hook`
- X `hook_blocks_a_handoff_summary`
- X `hook_supplies_a_handoff_summary`
- X `post_compaction_hook_appends_to_a_handoff_summary`
- X `work_after_the_compaction`

## Files that name hooks without an active hook in a test (fixtures and defaults)

These carry `Hooks` as a parameter or a default and are changed with the files above (7.1b point 6 and 7):

- `agent/execution/maintenance.rs`: 10 tests pass `Hooks::disabled()` to `fixture`/`fixture_with_mock` (`D`, no hook configured).
- `agent/agent_config_builder.rs`: 24 tests build the default `Hooks::disabled()` through the builder; this is the production default that 8.2 step (a) removes, the tests need no change.
- `test_utils/helpers.rs` (`UndoTestFixture::with_provider_and_hooks`, `with_registry`, `with_factory`: `hooks: Option<Hooks>` parameters), `test_utils/delegation.rs` (`TestHarness::new_with_hooks`, `new_with_workspace_members_and_hooks`, the `SessionStartHookFails` and `SessionStartGate` members), `delegation/root_fixtures.rs` (`root_over_parts_with_hooks`), `delegation/handoff_tests.rs` (`finishing_gate`), `delegation/root_tests.rs` (`stage_table` module), `agent/session_actor.rs` (`capturing_hooks`), `agent/execution_tests.rs` (`pre_tool_hooks`, `foreign_context_hook`).
- `querymt-agent`: `src/runtime_tests/handle/worktree_ops_ext.rs` (`config.hooks = hooks` at three tests, the six X tests above) and `src/api/agent.rs` (production: `AgentBuilder::hooks` builds the engine, kept until 8.2).
- The mesh files `delegation_loop_mesh_tests.rs`, `handle_mesh_tests.rs`, `tool_calls_mesh_tests.rs` build `querymt_agent_runtime::hooks::Hooks` and `TestHarness::new_with_hooks`.

## After the migration (review of the continued 7.1b, 2026-12-11)

The table above is the step-1 classification and stays as the user received it. After the migration the classes are: **K 99, E 0, X 6, total 105.** Changes: five X tests migrated as K with the engine half of each given an E home or none needed (deviations.md DEV-73: `tool_calls.rs` `genai_pre_tool_hook_spawn_failure_is_not_tool_execution`, engine half `hooks::tests::a_command_hook_that_cannot_start_fails_the_run`; DEV-74: `history_consistency_tests.rs` `restored_cards_survive_a_run_that_ends_before_its_next_request`; DEV-75: the three `handoff_tests.rs` gate tests), and one K test the probe missed (`tool_calls.rs` `genai_shell_refines_only_spawned_builtin_on_existing_span`, a blocking hook in one mode of a loop). The six X tests left are those of `querymt-agent` `src/runtime_tests/handle/worktree_ops_ext.rs`; where they go is a decision recorded under tasks.md 7.1b. Of the list above, every runtime, `test_utils` and mesh file is migrated and names no `crate::hooks`, `Hooks::new` or `HooksConfig`; `src/api/agent.rs` builds a `Hooks` only in production (`AgentBuilder::hooks`, line 1152), its tests build none.
