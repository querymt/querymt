# Tasks

Package aliases: `cargo t-runtime` / `cargo cl-runtime` run `querymt-agent-runtime` with its CI features (`remote,oauth,plugin-loaders,api`); `cargo t-agent` / `cargo cl-agent` do the same for `querymt-agent` (`dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`).

Tests that run a shell command are `#[cfg(unix)]` unless a task says otherwise.

## 1. Config shape and load-time checks

- [x] 1.1 Add `VarSource` (literal, `env`/`default`, `file`, `command`/`timeout_sec`) and `vars: BTreeMap<String, VarSource>` on `AgentSettings` (`config/single.rs`) and `DelegateConfig` (`config/delegates.rs`, including its hand-written `Debug`).
  - The field uses `#[serde(default, deserialize_with = "deserialize_vars")]` and a `schemars(schema_with = ...)` function in `config/schema.rs`.
  - `deserialize_vars` converts entry by entry and names the var and key in every error: no source, several sources, unknown key, `default` without `env`, `timeout_sec` without `command`, wrong value type.
  - A shared `validate_vars` checks name syntax, the 64-character limit and `timeout_sec` 1–60; `deserialize_vars` calls it.

  Covers system-prompt-templates / Config without vars loads unchanged, Each source shape loads, Invalid var name is rejected, Over-long var name is rejected, Var with two sources is rejected, Var with no source is rejected, Var with an unknown key is rejected, Out-of-range command timeout is rejected. Verify with tests of those names in snake_case in `config/tests.rs`, plus `vars_schema_lists_each_source_shape` next to the existing `schema_for!(SingleAgentConfig)` tests: `cargo t-runtime -E 'test(/config_without_vars|each_source_shape|invalid_var_name|over_long_var_name|var_with_two_sources|var_with_no_source|var_with_an_unknown_key|out_of_range_command_timeout|vars_schema_lists/)'`.
- [x] 1.2 Anchor `file` paths at load in `build_config_from_toml_value` (absolute under `base_path`, `~` expanded with `expand_tilde` from `crates/agent-core/src/path.rs`), keep the config folder for `QMT_PROFILE_DIR`, and reject `file` vars for inline configs (`PromptResolution::RejectFileRefs`). Covers system-prompt-templates / File var in an inline config is rejected, Home-relative file path is expanded. Verify with tests `file_var_in_an_inline_config_is_rejected`, `home_relative_file_path_is_expanded` and `var_file_path_is_anchored` (a load test asserting the absolute path): `cargo t-runtime -E 'test(/file_var_in_an_inline_config|home_relative_file_path|var_file_path_is_anchored/)'`.
- [x] 1.3 Merge each delegate's vars over the agent's at load, carry the merged map on `MemberBuildSpec` (`delegation/member.rs` `from_delegate_config`), and reject non-empty delegate `vars` in the `[quorum]` branch. Covers system-prompt-templates / Quorum delegate with vars is rejected. Verify with test `quorum_delegate_with_vars_is_rejected` plus a unit test of the merge order: `cargo t-runtime -E 'test(/quorum_delegate_with_vars|delegate_vars_merge_order/)'`.
- [x] 1.4 Refuse client-supplied vars: `MemberSpec::check_external` returns a new `RosterError::VarsNotAccepted { id }` (`delegation/roster.rs`) for a local agent with non-empty `vars`, literal values included. Add the code `vars_not_accepted` to the `RosterError` code table in `crates/py/querymt-agent-py/src/lib.rs`. Document the refusal beside the file-prompt rule in `docs/docs/agent/delegation.md`. Covers system-prompt-templates / Client-added agent with vars is refused. Verify with test `client_added_agent_with_vars_is_refused` in `agent/handle/roster_ext_tests.rs`, which sends a `querymt/agents/add` request and asserts the invalid-params error names the agent and the roster generation is unchanged: `cargo t-runtime -E 'test(/client_added_agent_with_vars_is_refused/)'`. Then `cargo check -p querymt-agent-py` with `PYO3_PYTHON` pointing at Python 3.10 or newer; if no such Python is available, say so and leave the binding check to CI.
- [x] 1.5 Document `[agent.vars]` and `[[delegates]] vars` in `docs/docs/agent/configuration.md`:
  - TOML path, value shapes, `timeout_sec` default 5 and range 1–60, the name rule
  - the 64 KiB cap measured before trimming, the regular-file rule and the 5-second file read limit
  - the inline-config rule, and `${UPPER}` load-time interpolation versus shell `$VAR`; var files are not interpolated
  - the trust model: who may declare and read vars, values from the session's directory are untrusted text, rendered prompts are stored in the session database
  - timeouts kill the whole process tree on Unix and only the shell on Windows; no shell on iOS
  - prompt-cache placement, and that every delegate session resolves again

  Update the "System prompts" and "Validation done at load time" sections of `crates/agent-runtime/knowledge/config.md` for `vars`. Verify the TOML examples in the page load with `cargo t-runtime -E 'test(/each_source_shape_loads/)'`, which uses the same snippet.

## 2. Validation of `vars.*` references

- [x] 2.1 Enable MiniJinja's `unstable_machinery` feature in `crates/agent-runtime/Cargo.toml` (crate-local, beside `builtins` and `serde`). Give `validate_template` (`template.rs`) the declared names:
  - accept `vars`, and `vars.<name>` for declared names; reject other `vars.*` paths by name
  - reject a subscript on `vars` found in the token stream (`minijinja::machinery::tokenize`: identifier `vars`, not preceded by `.`, followed by `[`) with an error pointing to `vars.<name>`
  - pass the declared set from `resolve_system_parts` / `ensure_inline_system_parts` (the agent's set for the agent, the merged set per delegate)
  - update the existing `validate_template` tests in `template.rs` and the test call in `crates/agent/src/profiles.rs` to pass an empty set
  - add a CHANGELOG.md "Unreleased" entry marked **BREAKING** for the `validate_template` signature

  Covers system-prompt-templates / Declared var passes validation, Undeclared var fails validation, Subscript access to vars is rejected, Prompt file referencing a var is validated, Delegate-only var is not visible to the root agent. Verify with tests of those names in snake_case, plus `subscript_check_ignores_other_names` (`{% set xs = [1] %}{{ xs[0] }}` passes) and `vars_alias_is_accepted_as_bare_vars` (the documented gap): `cargo t-runtime -E 'test(/declared_var_passes|undeclared_var_fails|subscript_access_to_vars|prompt_file_referencing_a_var|delegate_only_var_is_not_visible|subscript_check_ignores|vars_alias_is_accepted/)'`.

## 3. Source resolution

- [x] 3.1 Move the `sh -c` / `cmd /C` choice out of `hooks/runner.rs` into a shared helper that returns the program and args for the platform; `run_command_hook` keeps its decoding, stdin and timeout behaviour. Covers system-prompt-templates / Command runs on Windows through the platform shell, checked by unit test `command_runs_on_windows_through_the_platform_shell` (not unix-gated), which asserts the helper chooses `cmd /C` for the Windows target and `sh -c` otherwise without spawning anything (the Windows path itself is not run on macOS/Linux CI). Verify with `cargo t-runtime -E 'test(/command_runs_on_windows|hooks::runner|hooks::tests/)'`.
- [x] 3.2 Add `TemplateVars` and the per-source resolvers in `template.rs`:
  - `TemplateVars::new` runs `validate_vars` and refuses a relative `file` path
  - env: the process environment, then `default`, else a failure
  - file: regular file only, read through `take(65_537)`, a fixed 5-second timeout, no `${VAR}` interpolation
  - command: the shared spawn helper, null stdin and stderr, the session cwd falling back to the process cwd, `QMT_PROFILE_DIR`, one timeout over spawn, read and wait
  - file and command values are strict UTF-8, capped at 65,536 bytes before trimming, then `trim_end`
  - a failure leaves the name out of the result and `tracing::warn!` names it

  Covers system-prompt-templates / Unset env var uses its default, Unset env var without a default leaves the var undefined, Trailing newline is trimmed, Oversized value is a failure, Missing file leaves the var undefined, Non-regular file leaves the var undefined, Non-UTF-8 command output is a failure, Var file content is not interpolated, Command sees the session directory, Command without a session directory runs in the process directory, Command sees the profile folder. Verify with tests of those names in snake_case (`non_utf8_command_output_is_a_failure` for the UTF-8 one), which resolve and then render through `SessionTemplateContext`, plus `template_vars_refuse_a_relative_file_path` and `template_vars_recheck_names_and_timeouts`: `cargo t-runtime -E 'test(/unset_env_var|trailing_newline_is_trimmed|oversized_value_is_a_failure|missing_file_leaves|non_regular_file_leaves|non_utf8_command_output|var_file_content_is_not_interpolated|command_sees_the|command_without_a_session_directory|template_vars_refuse|template_vars_recheck/)'`.
- [x] 3.3 Kill a stopped command: on Unix spawn it in its own process group (`process_group(0)`), and on a timeout or an over-cap read signal the group with the existing `kill_process_group` before reaping the shell; keep `kill_on_drop(true)` as a backstop; on Windows kill the `cmd` process only. A command that exits zero is not killed. Covers system-prompt-templates / Timed-out command's processes are killed, Endless output stops the command. Verify with tests `timed_out_commands_processes_are_killed` (each pipeline member writes its pid to a file; the test checks them the way `assert_background_pid_gone` does for the probe) and `endless_output_stops_the_command` (`yes` with `timeout_sec = 30` finishes in under 5 s and its pid is gone): `cargo t-runtime -E 'test(/timed_out_commands_processes_are_killed|endless_output_stops_the_command/)'`.
- [x] 3.4 Add the reference scan and `resolve_template_vars(...).await` in `template.rs`:
  - `vars.*` paths from `undeclared_variables(true)` across all system strings select names; a bare `vars` selects every name; a string that does not parse is skipped
  - each selected name is resolved once, all together with `futures_util::future::join_all`; with no declared vars nothing is parsed
  - `SessionTemplateContextBuilder::vars(map)` takes the result, and `render` always passes it as `vars`, empty or not

  Covers system-prompt-templates / Unreferenced command var never runs, Iterating all vars resolves all of them, Var referenced twice is resolved once, Template syntax in a value is not evaluated. Verify with tests of those names in snake_case (the marker file must not exist; `runs.log` has exactly one line), plus `unparsable_prompt_is_skipped_by_the_reference_scan` and `vars_is_an_empty_map_when_nothing_is_declared` (`[{{ vars.x }}]` renders `[]`): `cargo t-runtime -E 'test(/unreferenced_command_var|iterating_all_vars|var_referenced_twice|template_syntax_in_a_value|unparsable_prompt_is_skipped|vars_is_an_empty_map/)'`.

## 4. Session creation wiring

- [x] 4.1 Add `template_vars: Arc<TemplateVars>` to `SessionProvider` (default empty) and `AgentConfigBuilder::with_template_vars`. Call it for the root agent in `crates/agent/src/api/agent.rs` and for config delegates in `delegation/member.rs` `build_local_member`. `SessionProvider::configure_new_session` awaits `resolve_template_vars` before `spawn_blocking_in_span` and hands the map to the builder inside the closure. Covers system-prompt-templates / Relative file path is read next to the profile, Environment var is read at session creation, Failing command falls back through the default filter, Timed-out command does not block the session. Verify with session-creation tests (built through `test_utils` like the existing provider tests, asserting the stored session LLM config's system text; the root is built from a loaded config with `TemplateVars` wired into `AgentConfigBuilder` the way `Agent::from_config` does, so the `crates/agent` wiring itself is covered by `cargo check` and the `querymt-agent` tests):
  - `relative_file_path_is_read_next_to_the_profile`
  - `environment_var_is_read_at_session_creation`, which loads the config while a uniquely named variable is unset, then sets it (`std::env::set_var` in an `unsafe` block, as `config/tests.rs` does; nextest runs each test in its own process) and creates the session
  - `failing_command_falls_back_through_the_default_filter`, which also asserts the warning through a tracing capture
  - `timed_out_command_does_not_block_the_session`, which asserts creation finishes in under 5 s with `timeout_sec = 1`

  Run: `cargo t-runtime -E 'test(/relative_file_path_is_read|environment_var_is_read_at_session_creation|failing_command_falls_back|timed_out_command_does_not_block/)'`.
- [x] 4.2 Delegate, protocol-member and client-added coverage. Covers system-prompt-templates / Delegate sees agent vars, Delegate var overrides agent var, Protocol profile cannot read config vars, Client-added agent cannot read config vars. Verify with tests:
  - `delegate_sees_agent_vars`
  - `delegate_var_overrides_agent_var`, also asserting the root renders its own value
  - `protocol_profile_cannot_read_config_vars`: the `DotagentsSubAgentPlan` a `.agents/agents/helper/agent.md` file lowers to, built through `MemberBuildSpec::from_protocol_plan` and `build_local_member` under a root that declares the var (with the mock model a preset would supply), whose rendered prompt contains `Token: []` and not the env value
  - `client_added_agent_cannot_read_config_vars`: a `querymt/agents/add` request adds `helper` under a root with `[agent.vars]`; the helper's session prompt must not contain the env value

  Run: `cargo t-runtime -E 'test(/delegate_sees_agent_vars|delegate_var_overrides_agent_var|protocol_profile_cannot_read_config_vars|client_added_agent_cannot_read_config_vars/)'`.
- [x] 4.3 Update `docs/docs/agent/profiles.md` ("Template Variables") with `{{ vars.<name> }}`, a short example for each source, `| default(...)` for failed sources, the no-subscript rule and the alias gap, and delegate inheritance (only `[[delegates]]` entries inherit; `.agents` profiles and agents added at runtime see no vars). Add a CHANGELOG.md "Unreleased" entry marked **BREAKING** for the new `vars` config key, which also names the `agents/add` refusal. Verify that the example used in the docs loads in test `each_source_shape_loads`, and that both CHANGELOG entries (this one and the one from 2.1) are present under `## Unreleased`.

## 5. Package checks

- [x] 5.1 `querymt-agent-runtime`: `cargo check -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`, then `cargo t-runtime -E 'test(/template|config::tests|hooks|session::provider|delegation|roster/)'`, then `cargo fmt -p querymt-agent-runtime -- --check`, then `cargo cl-runtime`; all pass.
- [x] 5.2 `querymt-agent` (the only direct downstream per `cargo tree -i querymt-agent-runtime --workspace --depth 1`): `cargo check -p querymt-agent --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`, then `cargo t-agent -E 'test(/profiles|confs/)'`, then `cargo fmt -p querymt-agent -- --check`, then `cargo cl-agent`; all pass (the zbus/systemd paths are not compiled on macOS).
- [x] 5.3 `querymt-agent-py` (changed in 1.4): with `PYO3_PYTHON` pointing at Python 3.10 or newer, `cargo check -p querymt-agent-py`, then `cargo fmt -p querymt-agent-py -- --check`, then `cargo clippy -p querymt-agent-py --all-targets -- -D warnings`; all pass. If no such Python is available, report that the binding is unverified locally.
- [x] 5.4 `openspec validate add-prompt-template-vars --strict` passes.
