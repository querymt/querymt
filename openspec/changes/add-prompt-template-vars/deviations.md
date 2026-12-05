# Deviations

## DEV-1: `resolve_template_vars` takes the agent id as a fourth argument
- Ref: design.md decision 5 (`resolve_template_vars(&TemplateVars, &initial_config.system, cwd)`), tasks.md 3.4
- Planned: three arguments (declarations, system prompts, cwd).
- Implemented: a fourth argument `agent_id: &str`, so the warning for a failed source can carry `agent_id` as decision 7 specifies (`tracing::warn!(agent_id, var = name, error = ...)`).
- Why: the function has no other way to know the agent id for the log event.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: needed to meet decision 7's warning fields; design.md decision 5's sequence diagram now shows the `agent_id` argument.

## DEV-2: Protocol-member and root session tests build the member/root from the lowered form, not from files on disk
- Ref: tasks.md 4.1 and 4.2 (`protocol_profile_cannot_read_config_vars`, `relative_file_path_is_read_next_to_the_profile` and the other session tests)
- Planned: a `.agents/agents/helper/agent.md` fixture; session-creation tests "built through `test_utils` like the existing provider tests".
- Implemented: `protocol_profile_cannot_read_config_vars` lowers a `DotagentsSubAgentPlan` with the body `Token: [{{ vars.token }}]` (the same plan `from_manifest` produces for such a file) through `MemberBuildSpec::from_protocol_plan`, gives it the mock model a preset would supply, and builds it with the root's own `MemberContext` (root declares the `token` var). The root-level tests (`delegation/template_vars_tests.rs`) wire `TemplateVars` into an `AgentConfigBuilder` from a loaded config exactly as `Agent::from_config` does, instead of calling `Agent::from_config`, so the `crates/agent/src/api/agent.rs` wiring is covered only by `cargo check` and the existing `querymt-agent` tests.
- Why: a protocol member lowered without a model preset has no provider and cannot open a session in a test; reading a `.agents` tree from disk adds nothing to what the lowered plan carries.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the test still runs the real `from_protocol_plan` -> `build_local_member` -> `configure_new_session` path under a root that declares the var; only file parsing (covered by the dotagents tests) is skipped. tasks.md 4.1 and 4.2 now describe the tests as written. Separately, the review found that the `.agents` `system-prompt.md` / `agents.md` bodies appended by `compose_prompt` to the root and config delegates could read and trigger vars; that is fixed in code (`TemplateVars::limit_to_parts`) and covered by `template::vars_tests::repository_prompt_parts_cannot_read_vars`.

## DEV-3: `cargo clippy -p querymt-agent-py --all-targets -- -D warnings` fails on code this change does not touch
- Ref: tasks.md 5.3
- Planned: the clippy command passes.
- Implemented: with `PYO3_PYTHON=/opt/homebrew/bin/python3.14`, `cargo check -p querymt-agent-py` and `cargo fmt -p querymt-agent-py -- --check` pass. Clippy stops with three `dead_code` errors in `crates/agent-runtime/src/auth/service.rs` (`flows`, `listener_slot`, `AuthTarget`, `AuthTarget::parse`), which this change does not touch. They appear because `querymt-agent-py` builds the runtime without the `oauth` feature.
- Why: the failure is in the dependency's feature-gated code, outside this change.
- Contradicts a requirement or design decision: no
- Status: resolved
- Resolution: the user chose to fix the dead code rather than exclude it. In `crates/agent-runtime/src/auth/service.rs`, `OAuthService.flows`, `OAuthService.listener_slot`, `AuthTarget` and `AuthTarget::parse` are now `#[cfg(feature = "oauth")]`, like the file's other OAuth-only items (every use of them is already in `oauth` code; `OAuthService::new` keeps its signature and drops the two arguments with `let _ = (flows, listener_slot)` when `oauth` is off). With those gone, clippy reached three more errors in `querymt-agent-py` itself, which were hidden behind the runtime failure: `clippy::too_many_arguments` on `PyAgent::create` and `PyAgent::list_sessions` (`lib.rs`) and `clippy::module_inception` on the `tests` module in `tests.rs`. They are fixed with `#[allow(clippy::too_many_arguments)]` on the two methods (as `add_subagent` already has) and `#[allow(clippy::module_inception)]` on that module. No behaviour changed. tasks.md 5.3 is back to its original wording and ticked.
- Ruling: resolved per the user's decision. Every use of the four gated items is in `oauth`-only code: `#[cfg(feature = "oauth")]` blocks in `service.rs`, the `oauth`-only `auth/service/mcp.rs`, and the `oauth`-gated tests. Both the no-`oauth` build (through `querymt-agent-py`) and the `oauth` build (`cargo cl-runtime`, `cargo cl-agent`) compile cleanly. The three py clippy allows are accepted. All three lints predate this change: the base commit has the same `create`/`list_sessions` argument lists and the same `tests.rs` module layout. They sit on PyO3 entry points whose Python keyword signatures fix the argument count, and they follow the existing `add_subagent` allow. Re-verified: the 5.3 commands, `cargo check`/`cl-runtime`/`fmt` for the runtime, `cargo cl-agent`, `cargo t-runtime -E 'test(/auth/)'` (97 passed), `cargo t-agent -E 'test(/auth/)'` (28 passed) and `openspec validate --strict` all pass.
- Ruling (earlier, now superseded): reproduced; `crates/agent-runtime/src/auth/` is unchanged since the start commit and the change touches no feature flag of the runtime, so the errors predate it. `cargo check -p querymt-agent-py` passes with the review's fixes. tasks.md 5.3 now excludes those pre-existing errors; 5.3 itself stays for the next coder.
