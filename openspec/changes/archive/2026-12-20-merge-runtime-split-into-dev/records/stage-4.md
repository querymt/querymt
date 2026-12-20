# Stage 4: merge `2b43608a4` (#1381, context budget and summary fit)

Previous point `535779636`; the branch side was `1090caf59` (stage 3 and its follow-up). Command: `tools/gm merge --no-ff --no-commit -X find-renames=30 2b43608a4`.

## Conflicts (task 5.1)

| File | Resolution |
|---|---|
| `.qmt/knowledge/evidence/crates/agent-runtime/knowledge/{README,delegation,execution}.md.json` | modify/delete; kept deleted, as in stages 1 and 2 |
| `crates/agent-kernel/src/session/{context_budget,summary_fit}.rs` | file location (new files in a renamed directory); the suggested kernel location is taken. Both modules were already declared in `session/mod.rs` by the merge (mergiraf, "Solved 2 conflicts", the `mod.rs` of `session` or `middleware`; both carry `dev`'s lines) |
| `Cargo.lock` | merged without a conflict, then taken from `dev` and settled with `cargo metadata` (D8). Its package set equals `dev`'s apart from the extracted packages. |
| `crates/workspace-hack/Cargo.toml` | branch side, then `cargo hakari generate`. The result equals `dev`'s file apart from `libp2p` and `netlink-proto`, which already differed at stage 3; `cargo hakari verify` works. The update is #1380 (gpui-kit 1.0, wasmtime 43). |
| `crates/agent-kernel/src/agent/history_consistency_tests.rs` | 3 hunks: the branch's `CompactionTrigger::at_window` stand-in with `dev`'s new window, `100_000` |
| `crates/agent-middleware/src/context.rs` | 1 hunk (test imports): branch side without `Stop`; the module's imports take `dev`'s change (`ContextPolicy` in, `Stop` out) |
| `crates/agent-worktree/src/lib.rs` | branch side (the block is no longer there); `dev`'s edit to `summarize_in_runtime` placed by hand in `crates/agent-kernel/src/agent/handle/handoff_steps.rs` (both summaries go through `summary_fit::for_handoff`) |
| `crates/agent-services/knowledge/sessions.md` | `dev`'s text with the kernel paths (task 5.3) |
| `crates/agent-kernel/knowledge/{README,execution}.md` | task 5.3 |

mergiraf also solved 1 conflict in `crates/agent-kernel/src/agent/agent_config.rs` (`KernelContext::context_policy`, `dev`'s 8 lines).

## Adaptations

- **Compaction moved from the middleware to the loop** (the point of #1381): `ContextMiddleware` no longer stops a step at the threshold; it supplies a `ContextPolicy` through `Middleware::context_policy`, and the loop compacts once the request is built. The kernel's stand-in `CompactionTrigger` (`test_utils/stand_ins.rs`) mirrored the old middleware and is changed the same way: it queues the usage notice at 80% and sets `ContextPolicy { compact_at_percent: Some(85), fallback_window: 32_000, manual_window: Some(max_tokens) }`.
- **New stand-in `FixedContextPolicy`** (`test_utils/stand_ins.rs`, re-exported by `test_utils`): `dev`'s two new kernel tests in `transitions.rs` (`fixture_with_compaction_policy`, `a_zero_fallback_window_is_no_limit`) built the package's `ContextMiddleware` only to supply a policy; they test what the loop does with it, so the stand-in supplies the same policy (the middleware's defaults, or `fallback_window: 0`). The test-support count is unchanged (167): the stand-ins are one fixture module.
- **Names the branch renamed**, in `dev`'s new code of `transitions.rs`: `AgentConfig` is `KernelContext` (3 signatures); `env.restricted_mesh_turn()` is `env.policy().restricted` (2 places; the branch replaced `dev`'s three earlier calls the same way); the test module `genai_trace_tests` imports `TimedChunks` from `output_limit_fixtures_tests`.
- **`Turn::prompt_basis` is `pub(crate)`** (`dev`: `pub`): the kernel's `turn` module is public under `test-support`, so the field was more visible than its type `PromptBasis` (`private_interfaces` warning). Nothing outside the kernel reads it.
- **`summary_fit::for_handoff` is `pub`, and `session::summary_fit` a `pub mod`** (`dev`: `pub(crate)` in one crate): `dev`'s `delegation/core.rs` calls it and is `querymt-agent-delegation` on the branch. Its other items stay `pub(crate)`.
- **Tests that follow their code (D3 rule 4)**: `continuation_and_mode_reminder_share_one_message` and `mode_reminder_compacted_away_is_stored_again` are in `crates/agent-middleware/src/mode_history_tests.rs` on the branch (they need `AgentModeMiddleware`). `dev` changed both (usage 900 to 90_000, window 1000 to 100_000); the merge brought them back into the kernel file. `dev`'s edits are applied to the middleware copies, and the kernel copies are removed; the copies matched `dev`'s apart from one import.
- `ContextPolicy` (task 5.2): the kernel exports it from `middleware` next to `TurnMiddleware` (`pub use middleware_driver::{ContextPolicy, …}`, the merge), and the root's `pub mod middleware { pub use querymt_agent_kernel::middleware::*; pub use querymt_agent_middleware::*; }` makes `querymt_agent::middleware::ContextPolicy` resolve; the middleware package exports no item of that name.

## Work list (`git diff --stat 535779636 2b43608a4` over the paths of design D3 rule 2): 30 files

Line counts: `dev`'s diff of the file / the staged diff of its landing file against `HEAD`.

| `dev` file | Merged into | State | `dev` / merged |
|---|---|---|---|
| `crates/agent-runtime/knowledge/README.md` | `crates/agent-kernel/knowledge/README.md` | resolved by hand (5.3) | |
| `crates/agent-runtime/knowledge/delegation.md` | `crates/agent-delegation/knowledge/delegation.md` | merged and read | +7 -0 / +7 -0 |
| `crates/agent-runtime/knowledge/execution.md` | `crates/agent-kernel/knowledge/execution.md` | resolved by hand (5.3) | |
| `crates/agent-runtime/src/agent/agent_config.rs` | `crates/agent-kernel/src/agent/agent_config.rs` | merged (mergiraf) and read | +8 -0 / +8 -0 |
| `crates/agent-runtime/src/agent/core.rs` | `crates/agent-kernel/src/agent/core.rs` | merged and read | +5 -0 / +5 -0 |
| `crates/agent-runtime/src/agent/execution/llm_retry.rs` | kernel, same path | merged and read | +33 -1 / +33 -1 |
| `crates/agent-runtime/src/agent/execution/maintenance.rs` | kernel, same path | merged and read | +58 -2 / +58 -2 |
| `crates/agent-runtime/src/agent/execution/transitions.rs` | kernel, same path | merged, adapted by hand (above) | +703 -29 / +706 -30 |
| `crates/agent-runtime/src/agent/execution/turn.rs` | kernel, same path | merged, `prompt_basis` `pub(crate)` | +18 -0 / +18 -0 |
| `crates/agent-runtime/src/agent/handle/ext_worktree_ops.rs` | `crates/agent-kernel/src/agent/handle/handoff_steps.rs` | placed by hand | +6 -4 / +6 -4 |
| `crates/agent-runtime/src/agent/history_consistency_tests.rs` | kernel, same path; `crates/agent-middleware/src/mode_history_tests.rs` | resolved by hand (above) | +30 -20 / +28 -18 and +3 -3 |
| `crates/agent-runtime/src/delegation/core.rs` | `crates/agent-delegation/src/core.rs` | merged, path adapted | +6 -7 / +8 -7 |
| `crates/agent-runtime/src/middleware/context.rs` | `crates/agent-middleware/src/context.rs` | resolved by hand (imports) | +99 -61 / +100 -63 |
| `crates/agent-runtime/src/middleware/context_warning_tests.rs` | `crates/agent-middleware/src/context_warning_tests.rs` | merged and read | +6 -6 / +6 -6 |
| `crates/agent-runtime/src/middleware/middleware_driver.rs` | kernel, same path | merged and read | +21 -0 / +21 -0 |
| `crates/agent-runtime/src/middleware/mod.rs` | kernel, same path | merged and read | +2 -2 / +2 -2 |
| `crates/agent-runtime/src/session/compaction.rs` | kernel, same path | merged and read | +530 -35 / +530 -35 |
| `crates/agent-runtime/src/session/context_budget.rs` | kernel, same path | new file placed (5.1) | +479 / +479 |
| `crates/agent-runtime/src/session/mod.rs` | kernel, same path | merged; `summary_fit` `pub mod` | +2 -0 / +2 -0 |
| `crates/agent-runtime/src/session/provider.rs` | kernel, same path | merged and read | +12 -1 / +12 -1 |
| `crates/agent-runtime/src/session/summary_fit.rs` | kernel, same path | new file placed; `for_handoff` `pub` | +710 / +710 |
| `crates/agent-runtime/src/test_utils/mocks.rs` | kernel, same path | merged and read | +9 -0 / +9 -0 |
| `crates/agent/examples/confs/{coder_delegate,hook_guarded_coder,learning_pair,repository_knowledge_coder,research_journal,single_coder,standup_bot}.toml` (7) | same | merged and read | |
| `crates/agent-services/knowledge/sessions.md` | same | resolved by hand | |

Gates 1 and 2 after 5.1: the marker search, `git ls-files crates/agent-runtime` and `rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src` print nothing.

## Kernel count and knowledge (tasks 5.2, 5.3)

- `session/` is a directory entry of the kernel file list, so neither new file needs an entry. `--measure-file session/summary_fit.rs`: lines 1-368, 368 production lines, which are the lines before its test module (line 369); the `#[cfg(test)] use querymt::chat::GenerationOptions;` at line 25 does not cut it, so it stays. `session/context_budget.rs`: lines 1-238, 238, test module at line 239.
- Knowledge: `dev`'s edits applied to `crates/agent-kernel/knowledge/{README,execution}.md` and `crates/agent-services/knowledge/sessions.md`, with `agent-kernel` paths in `knowledge_sources` (the two new files added), the `Source:` line and the links; `knowledge_paths` of `sessions.md` already covers `crates/agent-kernel/src/session/**`. `rg -n 'agent-runtime' crates/agent-kernel/knowledge crates/agent-services/knowledge` prints nothing, and every `crates/…` path the three notes name exists.

## Gates (task 5.4)

| Gate | Command | Result |
|---|---|---|
| focused | `cargo t-kernel -E 'test(/summary_fit\|context_budget\|compaction\|history_consistency/)'`; `cargo t-middleware -E 'test(/context/)'`; `cargo t-services -E 'test(/history_window\|atif/)'` | 206, 36, 43 passed |
| 4 | `cargo fmt -p` kernel, middleware, services, delegation, worktree, root `-- --check`; `cargo cl-kernel`, `cl-middleware`, `cl-services`, `cl-delegation`, `cl-worktree`, `cl-agent` | pass, no warning |
| 3 | the 19 `t-` aliases with `--no-run`; `cargo check -p querymt-agent --all-targets --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote` | no error |
| 5 | `python3 scripts/check-agent-kernel.py` | passed: 146 files, 49881 production lines (budget 49881), 2217 public items; test-support 167 (unchanged); DEV-252 row 4. The three files that grew most are the two new ones (`summary_fit.rs` +368, `context_budget.rs` +238) and `compaction.rs` (+220). |
| 6 | full `t-kernel`, `t-middleware`, `t-services`, `t-delegation`, `t-worktree`, `t-mesh`, `t-scheduler`, `t-acp`, `t-agent` | 1381, 167, 1176, 290, 38, 486, 44, 342, 808 passed |
| 7 | `cargo hakari verify` | works correctly |

Name list (`tools/nextest-names.sh`, 7044 names): every test name `dev` added in #1381 that the oracle lists is in it. Four names of stage 3 are gone, all as on `dev`: `stop_hook_continuation_survives_a_compaction_before_notices_are_stored` was renamed by `dev` to `stop_hook_continuation_survives_a_compaction_caused_by_reply_usage`; `test_on_step_start_at_compact_threshold_triggers_compaction`, `test_on_step_start_at_threshold_with_auto_compact` and `test_on_step_start_below_compact_threshold_does_not_compact` were removed by `dev` with the step-start compaction (replaced by `test_on_step_start_never_stops_for_compaction` and the three `context_policy_*` tests). None of the four is in the oracle. 26 oracle names are still missing (stages 5 and 6).

## Commit, remerge diff, CI (task 5.5)

Merge commit `e6c21ea80` (parents `1090caf59`, `2b43608a4`), tagged `merge-stage-4` locally, pushed (`1090caf59..e6c21ea80`).

`git show --remerge-diff HEAD --stat`:

```
 .../crates/agent-runtime/knowledge/README.md.json  |  52 ---
 .../agent-runtime/knowledge/delegation.md.json     | 105 ------
 .../agent-runtime/knowledge/execution.md.json      | 159 --------
 Cargo.lock                                         |   1 -
 crates/agent-delegation/src/core.rs                |   4 +-
 crates/agent-kernel/knowledge/README.md            |  14 +-
 crates/agent-kernel/knowledge/execution.md         |  14 +-
 crates/agent-kernel/src/agent/agent_config.rs      |   8 +-
 .../src/agent/execution/transitions.rs             |  32 +-
 crates/agent-kernel/src/agent/execution/turn.rs    |   2 +-
 .../agent-kernel/src/agent/handle/handoff_steps.rs |  10 +-
 .../src/agent/history_consistency_tests.rs         | 137 +------
 .../src/middleware/middleware_driver.rs            |  14 +-
 crates/agent-kernel/src/middleware/mod.rs          |   4 +-
 crates/agent-kernel/src/session/mod.rs             |  11 +-
 crates/agent-kernel/src/session/summary_fit.rs     |   2 +-
 crates/agent-kernel/src/test_utils/mod.rs          |   4 +-
 crates/agent-kernel/src/test_utils/stand_ins.rs    |  77 +++-
 crates/agent-middleware/src/context.rs             |  26 +-
 crates/agent-middleware/src/mode_history_tests.rs  |   6 +-
 crates/agent-runtime/src/middleware/mod.rs         |  66 ----
 crates/agent-services/knowledge/sessions.md        |   7 +-
 crates/agent-worktree/src/lib.rs                   | 402 ---------------------
 crates/workspace-hack/Cargo.toml                   |  39 +-
 .../records/stage-4.md                             |  80 ++++
 .../changes/merge-runtime-split-into-dev/tasks.md  |  12 +-
 .../deviations.md                                  |   1 +
 scripts/agent-kernel-allowance.json                |   2 +-
 scripts/agent-kernel-public-api.txt                |  18 +
 29 files changed, 241 insertions(+), 1068 deletions(-)
```

Entries that come from `--remerge-diff` merging with plain git, not from hand work: the three evidence deletions; `crates/agent-runtime/src/middleware/mod.rs` (66 deleted: plain git keeps `dev`'s edited file at the old path, the wrapper's `find-renames=30` pairs it with the kernel's); `crates/agent-worktree/src/lib.rs` (402 deleted: the block the branch moved, which plain git puts back in the conflict); and the `session/mod.rs`, `middleware/mod.rs`, `agent_config.rs`, `middleware_driver.rs` lines that mergiraf resolved. `Cargo.lock` and `crates/workspace-hack/Cargo.toml` are the D8 regeneration.

**A finding the baseline did not have, fixed in a follow-up.** The repository-knowledge check of the first run reported `reference_broken` at `crates/agent-kernel/knowledge/execution.md:375`: `dev`'s new text links `delegation.md` in the same directory, and on the branch that note is `crates/agent-delegation/knowledge/delegation.md`. The path check of 5.3 read only `crates/…` paths, not relative links. Commit `d02b775b5` points the link at the delegation package; every relative link of the four notes this stage touched now resolves, and the check run locally (`cargo build -p querymt-agent --example repository_knowledge --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`, then `repository_knowledge --root . check`) gives the 29 findings below.

**The 29 findings**: the baseline's, with three `sessions.md` findings three lines lower (104 to 107, 112 to 115, 96 to 99), because `dev`'s text adds three lines above them in "Three compaction layers". Same records, same sections.

CI (`workflow_dispatch`, `-R querymt/querymt`):

| Workflow | Run | Result |
|---|---|---|
| Lint at `e6c21ea80` | [50392831921](https://github.com/querymt/querymt/actions/runs/50392831921) | success |
| Test Agent at `e6c21ea80` | [50392827027](https://github.com/querymt/querymt/actions/runs/50392827027) | Detect, Clippy, Standalone (upper, lower) success. Tests: `7064 tests run: 7064 passed, 29 skipped` (stage 3: 6993; +75 names of #1381, -4 that `dev` removed or renamed); fails only in the knowledge check, with 30 findings: the 29 above and the broken link. |
| Lint at `d02b775b5` | [50395192192](https://github.com/querymt/querymt/actions/runs/50395192192) | success |
| Test Agent at `d02b775b5` | [50395188269](https://github.com/querymt/querymt/actions/runs/50395188269) | Detect, Clippy, Standalone (upper) success. Tests: `7064 passed, 29 skipped`; fails only in the knowledge check with the 29 findings above (the same as the local run). Standalone (lower), attempt 1, hung on the runner's network (checkout 5 min, Rust setup 17 min, then `cargo metadata` in "Disable workspace-hack" for over 30 min; the same step was refused by github.com in stage 3); the run was cancelled and the job re-run: attempt 2 success, that step in 36 s. No failure the baseline does not have. |

The user's go for stage 5: given ("go ahead").
