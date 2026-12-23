# Tasks

## 1. Stop hook input carries the final reply

- [x] 1.1 Add `last_assistant_message: String` to `StopRequest` (`crates/agent-kernel/src/extension/hook_stages.rs`) and fill it in `run_stop_hook` (`crates/agent-kernel/src/agent/execution/mod.rs`) from the turn's final assistant message: text parts in order, no reasoning or tool calls, `""` when there is no text (design D7). Update the kernel's test constructors of `StopRequest` (`scripted_stage_handler_tests.rs` and others found by `cargo check -p querymt-agent-kernel --all-targets`). Verify: `cargo check -p querymt-agent-kernel --all-targets`.
  - Done: the text comes from `History::last_reply_text` (latest stored assistant message; `Text` parts and `Output` text, in order) and `run_stop_hook` now takes the `Turn`. `cargo check -p querymt-agent-kernel --all-targets` passed after fixing `scripted_stage_handler_tests.rs`, the only other constructor.
- [x] 1.2 Add `last_assistant_message` to `StopCommandInput` (`crates/agent-hooks/src/schema.rs`) and pass it in `HookEngine::run_stop` (`crates/agent-hooks/src/engine.rs`). Regenerate the `stop.command.input.schema.json` fixture with the crate's schema generation test. Covers agent-hooks / Stop input carries the reply text, Reply without text, Reply cut off by the token limit, Stop input schema names the field. Tests in `crates/agent-hooks/src/tests.rs`: `stop_input_carries_the_reply_text`, `reply_without_text`, `reply_cut_off_by_the_token_limit`, `stop_input_schema_names_the_field`. Each runs a command hook that echoes its stdin field into its reason, except the last, which reads the generated schema. Verify: `cargo t-hooks -E 'test(/stop_input_carries_the_reply_text|reply_without_text|reply_cut_off_by_the_token_limit|stop_input_schema_names_the_field/)'`.
  - Done: fixture regenerated with `cargo t-hooks --run-ignored only -E 'test(/regenerate_committed_hook_schemas/)'` (only `stop.command.input.schema.json` changed). The three behaviour tests run a command hook that stores its stdin (`cat > stop-input.json`) and assert the `last_assistant_message` value read from it, instead of echoing the field into the reason: the stored input is exact for JSON-escaped text and the empty string. `cargo t-hooks`: 56 passed, 1 skipped (the ignored regeneration helper).
- [x] 1.3 Add a kernel-level test that the turn loop passes the stored reply: a scripted provider replies "Merged 3.1. STATUS: DONE", and a recording stop stage handler sees that text. Name it `turn_passes_the_final_reply_to_the_stop_stage`, in the kernel's execution tests. Verify: `cargo t-kernel -E 'test(/turn_passes_the_final_reply_to_the_stop_stage/)'`.
  - Done: 1 passed, 1400 skipped.
- [x] 1.4 Docs: `docs/docs/agent/hooks.md`. Add `last_assistant_message` to the stop input description and a stop example that reads it. Add a CHANGELOG Unreleased entry marked **BREAKING** (new required stop input field). Verify: the docs example's script, fed the documented input, prints the documented output (run it by hand and record the command in the task note).
  - Done: section "stop reads the final reply" in `docs/docs/agent/hooks.md`; CHANGELOG Unreleased, Changed, marked **BREAKING**. Ran the script from the page as `/tmp/stop-status.sh` with `echo '{"stop_reason":"EndTurn","last_assistant_message":"Merged 3.1. STATUS: DONE"}' | sh stop-status.sh` (prints `{}`), the same with `"Merged 3.1."` and with `""` (both print `{"continue":false,"reason":"End the run with a STATUS: line."}`), matching the page.
- [x] 1.5 Checks for group 1, in order: `cargo check -p querymt-agent-kernel -p querymt-agent-hooks`, `cargo t-kernel`, `cargo t-hooks`, `cargo fmt -p querymt-agent-kernel -p querymt-agent-hooks -- --check`, `cargo cl-kernel`, `cargo cl-hooks`.
  - Done: check passed; `cargo t-kernel` 1393 passed, 8 skipped; `cargo t-hooks` 56 passed, 1 skipped; `cargo fmt ... --check` passed after `cargo fmt` reformatted one line in `execution/stage.rs`; `cargo cl-kernel` and `cargo cl-hooks` clean.

## 2. Delegates accept and run their own hooks

- [x] 2.1 Add `#[serde(default)] pub hooks: HooksConfig` to `DelegateConfig` (`crates/agent-config/src/config/delegates.rs`) with doc comment and JsonSchema. Validate it with the `[agent.hooks]` validation, errors prefixed with the delegate id. Copy it into `MemberBuildSpec::hooks` in `MemberBuildSpec::from_delegate_config` (`crates/agent-config/src/config/member.rs`) and update the field's doc comment. Covers agent-configuration / Delegate hooks load, Invalid delegate hook is rejected. Tests in `crates/agent-config/src/config/tests.rs`: `delegate_hooks_load`, `invalid_delegate_hook_is_rejected`, plus `delegate_hooks_default_to_none`. Verify: `cargo t-config -E 'test(/delegate_hooks_load|invalid_delegate_hook_is_rejected|delegate_hooks_default_to_none/)'`.
  - Done: validation is `validate_delegate_hooks` in `loader.rs`, called for `[agent]` and `[quorum]` delegates (the error reads `delegate 'coder' hooks: ... invalid matcher regex `(``); the loader also sets each delegate's `hooks.base_dir` to the config folder. 3 passed. `config-all-sections.json` (recorded Debug dump of the loaded config) gained the 22 lines of the new `hooks` field of the delegate, nothing else.
- [x] 2.2 Add the `HooksMember` member installer in `crates/agent-hooks` (design D6). It adds `factory(hooks)` to a member whose `hooks` is non-empty, with `base_dir` from the config. List it in the composition root next to the root's hooks factory (`crates/agent/src/api/agent.rs` `AgentBuilder::build`). Covers agent-configuration / Delegate pre_tool_use hook blocks a call, Hook runs in the delegate's worktree, Handoff delegate runs its own hooks, Delegate without hooks runs none. Tests in `crates/agent/src/runtime_tests/hook_stages.rs`: `delegate_pre_tool_use_hook_blocks_a_call`, `hook_runs_in_the_delegates_worktree` (isolated delegate, workspace service on a temp repository), `handoff_delegate_runs_its_own_hooks`, `delegate_without_hooks_runs_none`. Verify: `cargo t-agent -E 'test(/delegate_pre_tool_use_hook_blocks_a_call|hook_runs_in_the_delegates_worktree|handoff_delegate_runs_its_own_hooks|delegate_without_hooks_runs_none/)'`.
  - Done: `HooksMember` is private to `crates/agent-hooks/src/extension.rs` and registered by the new `member_factory()` extension (as `member_factory` of the middleware does), which `AgentBuilder::build` lists unconditionally next to the root's hooks factory: the root may have no hooks while a delegate has. Delegates are built from TOML in the tests (`delegate_rig`: temporary git repository, workspace service when a delegate is isolated). 4 passed; with the `member_factory()` line removed, the first three fail and `delegate_without_hooks_runs_none` passes, as it should. The lifecycle order test `lifecycle_order_of_the_default_composition` lists the new `member hooks` extension.
- [x] 2.3 Update `crates/agent/src/runtime_tests/member_parity.rs` `member_gets_what_its_parent_provides`. Keep the accepted hook-stage differences for a member without hooks, with the reason "the member declares no hooks". Add `member_with_hooks_handles_the_hook_stages`: a member whose spec has hooks handles the ten hook stages like its root. Verify: `cargo t-agent -E 'test(/member_gets_what_its_parent_provides|member_with_hooks_handles_the_hook_stages/)'`.
  - Done: 2 passed. The new test asserts that the member shows no `stage:` difference at all against its root (the ten hook stages and the five delegation stages).
- [x] 2.4 Make `querymt/agents/add` refuse `hooks` on a `local` member, with the error "`hooks` is only supported for configured delegates", next to the `peer` refusal (`crates/agent-core/src/delegation/roster.rs` error and the add handler's validation). Covers agent-roster / Hooks are not accepted for a member added at runtime. Test `hooks_are_not_accepted_for_a_member_added_at_runtime` in `crates/agent-delegation/src/roster_ext_tests.rs` asserts the error and an unchanged generation. Verify: `cargo t-delegation -E 'test(/hooks_are_not_accepted_for_a_member_added_at_runtime/)'`.
  - Done: `RosterError::HooksUnsupported`, raised by `MemberSpec::check_external`, which every external add passes through (hooks that are off or without groups are no hooks and are accepted). 1 passed. The Python bindings map the new variant to their catch-all code `error`; they do not expose `hooks`.
- [x] 2.5 Docs:
  - `docs/docs/agent/configuration.md`: the delegate key list gains `hooks`, with a short example.
  - `docs/docs/agent/hooks.md`: a "Delegate hooks" section; delegates do not inherit `[agent.hooks]`; `agents/add` refuses `hooks`; update "Current Limitations".
  - CHANGELOG Unreleased entry.
  - Verify: `rg -n 'hooks' docs/docs/agent/configuration.md` shows the new key in the delegate list.
  - Done: `rg -n 'hooks' docs/docs/agent/configuration.md` lists the delegate key line and the delegate `hooks` example; `docs/docs/agent/hooks.md` has "Delegate hooks" and updated limitations; CHANGELOG Unreleased, Added, marked **BREAKING (Rust API)**.
- [x] 2.6 Checks for group 2, in order:
  - `cargo check -p querymt-agent-config -p querymt-agent-hooks -p querymt-agent-delegation`
  - `cargo t-config`, `cargo t-hooks`, `cargo t-delegation`
  - `cargo t-agent -E 'test(/runtime_tests::|profiles::/)'`
  - `cargo fmt -p querymt-agent-config -p querymt-agent-hooks -p querymt-agent-delegation -p querymt-agent -- --check`
  - `cargo cl-config`, `cargo cl-hooks`, `cargo cl-delegation`, `cargo cl-agent`
  - Done: check passed; `t-config` 271 passed, 1 skipped; `t-hooks` 56 passed, 1 skipped; `t-delegation` 292 passed; `t-agent` filter 491 passed, 328 skipped; fmt passed; the four clippy aliases are clean. In a first shared run two remote scheduler tests (`test_querymt_schedule_get_remote_returns_schedule`, `test_querymt_schedule_ext_create_remote_missing_session_surfaces_error`) timed out at 15 s; both pass alone, on HEAD and on this tree, and in the second full run (network-timing flake).

## 3. Coder-team roster, modes and settings

- [x] 3.1 In `crates/agent/examples/confs/coder_team.toml`:
  - Set the orchestrator `mode = "build"`, remove the `agent_mode` middleware entry and set `[agent.execution.prompt_cache] ttl_secs = 3600` (design D3).
  - Set the context thresholds of design D4 for the orchestrator, coder and reviewer, with a comment on the 1M-token assumption.
  - Update the header comment block to describe the five members and the decision flow.
  - Covers coder-team-profile / Orchestrator mode and tools, Thresholds per member (orchestrator, coder, reviewer), Orchestrator cache lifetime.
  - Done: `coder_team.toml` header rewritten for five-role decision flow, build mode, `agent_mode` entry removed, `prompt_cache` 3600, `max_stop_hook_continuations = 3`, thresholds 25/30, 15/25, 15/25 with the 1M-token comment. The header lists four delegates (coder, reviewer, arbiter, explorer) plus the orchestrator: five members.
- [x] 3.2 Add the `arbiter` delegate to the profile:
  - `isolation = "shared"`, `claude-opus-5-5`, `reasoning_effort = "high"`.
  - Read and search tools plus `repo_knowledge_*`.
  - Context middleware at 30/40.
  - System prompt in a new file `crates/agent/examples/prompts/coder_team_arbiter.md`: inputs, reply lines `RULING DEV-<n>:` / `ESCALATE DEV-<n>:`, the authority and escalation list of design D2, checking the reviewer's options against the code.
  - Place it after `reviewer` in the delegate list.
  - Covers coder-team-profile / Coder team roster and isolation, Arbiter has no editing or shell tool, Arbiter prompt states its authority and escalation.
  - Done: `arbiter` (shared, `claude-opus-5-5`, high effort, read tools and `repo_knowledge_*`, no `question` or `browse`, thresholds 30/40) between `reviewer` and `explorer`; prompt in `coder_team_arbiter.md`. Besides the `RULING`/`ESCALATE` lines the prompt defines an `AMEND tasks.md DEV-<n>:` line, so a ruling can carry the exact new task text for the next delegate to apply (the arbiter writes nothing).
- [x] 3.3 Extend `crates/agent/src/profiles.rs` `coder_team_profile_loads`, and add tests named after the scenarios, each reading the loaded profile:
  - `coder_team_roster_and_isolation` (`coder`, `reviewer`, `arbiter`, `explorer` with their isolation)
  - `arbiter_has_no_editing_or_shell_tool` (also builds the runtime with `Agent::builder_from_config`)
  - `orchestrator_mode_and_tools`
  - `thresholds_per_member`
  - `orchestrator_cache_lifetime`
  - `arbiter_prompt_states_its_authority_and_escalation` (resolved system prompt contains the reply lines and the escalation list)
  - Verify: `cargo t-agent -E 'test(/profiles::/)'`.

  - Done: all six tests added, `coder_team_profile_loads` extended for the roster and the arbiter's repository tools. `cargo t-agent -E 'test(/profiles::/)'`: 87 passed.
## 4. Coder-team prompts: verdicts, ledger, rounds

- [x] 4.1 Rewrite the reviewer prompt. Move it from inline TOML to `crates/agent/examples/prompts/coder_team_reviewer.md`, referenced by `{ file = ... }` and inlined by `embedded_coder_team_profile_toml`.
  - Verdict lines `VERDICT: PASS` / `VERDICT: FAIL` with `NEEDS-CODER:` and `NEEDS-DECISION:`; no `NEEDS-USER`.
  - Rulings applied from the arbiter and the user, with `Decided by:`.
  - Closed entries moved to `deviations-archive.md` at the end of the round.
  - Check tiers (reuse the coder's results when HEAD matches; records-only rounds run no build and no external review).
  - Dates and commit ids from tool output.
  - Keep the existing handoff, BLOCKED and whole-change review rules.
  - Covers coder-team-profile / Reviewer prompt names the verdict lines.
  - Done: `coder_team_reviewer.md`; the inline prompt is gone from the TOML. Interpretation: "tier" labels are `While building`, `End of a coder round` / `Review` and the `records-only round` rule.
- [x] 4.2 Rewrite `crates/agent/examples/prompts/coder_team_coder.md`:
  - The ledger entry format with `Decision: reviewer | arbiter | user` and the about-150-word limit, replacing `Contradicts ...`.
  - Dates and commit ids from tool output.
  - Check tiers (changed packages while building, full list once at the end of the round).
  - Edit with the edit tools or `ast-grep`, never in-place shell edits.
  - Record rulings given in the task word for word as its first commit.
  - Covers coder-team-profile / Ledger format in the prompts (with 4.1).
  - Done: `coder_team_coder.md`. Ambiguity, flagged for the user: the task says to record given rulings "as its first commit", while the coder prompt keeps the rule that coders do not commit (the orchestrator merges the worktree). The prompt makes it the coder's first step: write the rulings word for word into the ledger, with `Decided by:`. No git commit is asked for.
- [x] 4.3 Rewrite `crates/agent/examples/prompts/coder_team_orchestrator.md`:
  - The loop of design D1: review, then arbiter on `NEEDS-DECISION`, then one `question` batch for `ESCALATE` entries with options, a recommendation and the escalation reason, then the next delegate with `handoff_from` D1 and the rulings verbatim.
  - Merge on PASS only when a task group is done or the next step moves files.
  - The explorer may prepare the next task while a review runs (`max_parallel` 2).
  - Run state in todos (design D8).
  - The per-task report line.
  - End every run with `STATUS: DONE`, `STATUS: WAITING-USER` or `STATUS: BLOCKED <reason>`.
  - Keep the cancel, failure and merge-refusal sections.
  - Covers coder-team-profile / Orchestrator prompt routes decisions through the arbiter, Prompts state worktree reuse and check tiers.
  - Done: `coder_team_orchestrator.md` rewritten (run state in todos, loop with arbiter and one `question` batch, worktree reuse, merge rule, per-task report line, `STATUS:` line, cancel/failure/merge-refusal sections kept; failures and refused merges now end with `STATUS: BLOCKED` or `WAITING-USER`).
- [x] 4.4 Add tests in `crates/agent/src/profiles.rs`, reading the resolved system prompts of the loaded profile: `reviewer_prompt_names_the_verdict_lines`, `ledger_format_in_the_prompts`, `orchestrator_prompt_routes_decisions_through_the_arbiter`, `prompts_state_worktree_reuse_and_check_tiers`. Verify: `cargo t-agent -E 'test(/profiles::/)'`.

  - Done: 4 tests added; `cargo t-agent -E 'test(/profiles::/)'`: 87 passed.
## 5. Coder-team guards

- [x] 5.1 Add the shell edit guard of design D5 as an inline `sh -c` `pre_tool_use` hook (matcher `^shell$`) under `[delegates.hooks]` of `coder` and `reviewer`. Covers coder-team-profile / sed in place is blocked, Inline Python file write is blocked, Build and read commands run.
  - Done: inline POSIX `sh` guard in `[[delegates.hooks.pre_tool_use]]` of `coder` and `reviewer`. The hook input is flattened (`tr` of JSON punctuation to spaces) so both `command` strings and `command` + `args` calls match; `sed -i`, `sed -ni`, `--in-place`, `perl -pi`/`-i.bak`, and inline python/ruby/node writes are blocked. Tried by hand on 14 blocked and 14 allowed commands before embedding.
- [x] 5.2 Add the search-root guard (matcher `^(search_text|glob)$`) to every member with `search_text` or `glob`: `[agent.hooks]` for the orchestrator, `[delegates.hooks]` for the others. Covers coder-team-profile / Search from the root is blocked, Search inside the checkout runs.
  - Done: guard on the orchestrator (`[agent.hooks]`), `coder`, `reviewer`, `arbiter` and `explorer`; blocks `/`, `~`, `$HOME` and the hook's own `$HOME`.
- [x] 5.3 Add the run-status guard as an `[agent.hooks] stop` hook and set `[agent.execution] max_stop_hook_continuations = 3`. Covers coder-team-profile / Run ends without a status line, Run ends with a status line.
  - Done: `[agent.hooks] stop` hook plus `max_stop_hook_continuations = 3`; a `STATUS:` word that is not at the start of a line does not count.
- [x] 5.4 Add tests in `crates/agent/src/profiles.rs`. Each takes the hook command from the loaded profile, runs it with `sh` on a hook input JSON built by the hooks crate's input types, and asserts block or pass:
  - `sed_in_place_is_blocked`
  - `inline_python_file_write_is_blocked` (both `-c` and heredoc forms)
  - `build_and_read_commands_run` (`cargo check -p foo`, `sed -n '1,20p' src/lib.rs`, `git status`)
  - `search_from_the_root_is_blocked`
  - `search_inside_the_checkout_runs`
  - `run_ends_without_a_status_line`
  - `run_ends_with_a_status_line`
  - Verify: `cargo t-agent -E 'test(/profiles::/)'`.
  - Done: 7 tests added (`cargo t-agent -E 'test(/profiles::/)'`: 87 passed). `search_from_the_root_is_blocked` asserts the guard exists on all five members that have a search tool.
- [x] 5.5 Docs:
  - `docs/docs/agent/profiles.md` and `docs/docs/agent/examples.md`: the coder-team section describes the five members, the decision flow (a mermaid sequence diagram), the guards, the thresholds' model assumption and the run status line.
  - CHANGELOG Unreleased entry marked **BREAKING** for coder-team users.
  - Verify: `rg -n 'arbiter' docs/docs/agent/profiles.md docs/docs/agent/examples.md` finds the new text.
  - Done: `examples.md` (five members, mermaid sequence diagram, decisions, check tiers, status line, guards, thresholds), `profiles.md`, `configuration.md` lists, CHANGELOG **BREAKING (profile behavior)**. `rg -n 'arbiter' docs/docs/agent/profiles.md docs/docs/agent/examples.md` finds 6 lines.
- [x] 5.6 Checks for groups 3 to 5: `cargo t-agent -E 'test(/profiles::/)'`, `cargo fmt -p querymt-agent -- --check`, `cargo cl-agent`.

  - Done: `t-agent` profiles filter 87 passed; fmt passed; `cl-agent` clean. The repository-knowledge corpus check flagged 10 records of `crates/agent/knowledge/profiles.md` (source `profiles.rs` changed); the note's content (embedded catalog, fingerprints, locks) is untouched by the test-only edits, so they were acknowledged with `repository_knowledge acknowledge ... --apply`; `check` then reports no findings.
## 6. Integration

- [x] 6.1 Downstream checks:
  - `cargo tree -i querymt-agent-hooks --workspace --depth 1` and `cargo tree -i querymt-agent-config --workspace --depth 1`.
  - Run the `t-` alias of every listed agent package and `cargo t-agent --no-run`.
  - Check `querymt-gpui`: `cargo t-gpui --no-run`. It reads embedded profiles through ACP only; confirm no build change is needed.
  - Done: `cargo tree -i` shows `querymt-agent` as the only dependent of `querymt-agent-hooks`; config and core have the feature packages as dependents. Ran `t-dotagents` 238, `t-mesh` 493, `t-middleware` 167, `t-providers` 146, `t-skills` 245, `t-worktree` 38, `t-acp` 342, `t-scheduler` 44, `t-services` 1189, `t-knowledge` 451, `t-sqlite` 372, `t-index` 162 passed; `t-agent` 833 passed; `t-agent --no-run` and `t-gpui --no-run` build. No gpui change needed. zbus/systemd features only take effect on Linux and stay unverified on macOS.
- [ ] 6.2 Manual run, recorded in the task note. Start a `coder-team` session (qmtcode or desktop) on a small OpenSpec change in a scratch repository, with one planned deviation. Confirm:
  - the review's `NEEDS-DECISION` reaches the arbiter;
  - a ruling reaches the next coder in the same worktree without a question to the user;
  - an escalation arrives as one batched question;
  - the run ends with a `STATUS:` line.
  - NOT DONE: needs a live `coder-team` session against a real model on a scratch repository, with API credentials and an interactive user for the escalation. It was not run here; the pieces it would confirm are covered separately (guards, prompts and delegate hooks by tests) but the end-to-end behaviour is unverified.
- [x] 6.3 `openspec validate tune-coder-team-for-long-runs --strict`.

  - Done: `openspec validate tune-coder-team-for-long-runs --strict`: valid.

## 7. Review follow-up

- [x] 7.1 Stop input: take `last_assistant_message` from the reply itself (`Turn::last_reply_text`), not from the history, and share the continuation code of both stop paths (`continue_for_stop_hook`). Covers agent-hooks / Reply cut off while reasoning. Test `reasoning_only_cut_off_passes_no_older_reply_to_the_stop_stage`.
- [x] 7.2 Remove the profile's hooks and `max_stop_hook_continuations` (supersedes 5.1 to 5.4 and their tests); the prompts carry the editing rules and the status line (D5). Tests `coder_team_declares_no_hooks`, `prompts_tell_coder_and_reviewer_how_to_edit`.
- [x] 7.3 `search_text` and `glob` refuse the filesystem root. Covers search-tools. Test `walk_root_refuses_only_the_filesystem_root`.
- [x] 7.4 Run the arbiter by `handoff_from` in the reviewed worktree (D1). Tests `arbiter_rules_in_the_reviewed_worktree`, `handoff_puts_a_shared_member_in_the_worktree`.
- [x] 7.5 Docs and CHANGELOG: MCP handlers cannot read the stop input, quoted `$QMT_PROFILE_DIR`, upgrade procedure, mesh peers and hooks.
- [x] 7.6 Tie check results to a tree id instead of `HEAD` (D9). Test `check_results_are_tied_to_the_code_they_ran_on`.
- [x] 7.7 Drop wall time from the run state and the report (D8): the orchestrator has no clock.
