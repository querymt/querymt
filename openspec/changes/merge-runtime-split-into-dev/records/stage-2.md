# Stage 2: merge `d0af88356` (#1370 steering, rmcp 3.15.0)

Previous point `632b975b0`; the branch side was `7dae26e1c`. Command: `tools/gm merge --no-ff --no-commit -X find-renames=30 d0af88356`.

## Conflicts

| File | Kind | Resolution |
|---|---|---|
| `.qmt/knowledge/evidence/crates/agent-runtime/knowledge/README.md.json` | modify/delete | stays deleted (design D8) |
| `.qmt/knowledge/evidence/crates/agent-runtime/knowledge/execution.md.json` | modify/delete | stays deleted (design D8) |
| `crates/agent-runtime/src/control/capabilities.rs` | modify/delete | `dev`'s edit placed by hand (below), the file deleted (design D3 rule 7) |
| `Cargo.lock` | content | `dev`'s side (`git checkout --theirs`), then `cargo metadata` (design D8): rmcp 3.15.0, rusqlite 0.43.0 as on `dev`; the workspace version of `dev` (1.1.0) on every package |
| `crates/workspace-hack/Cargo.toml` | `merge=binary` (its `.gitattributes`), our side left | `cargo hakari generate` (design D8): rmcp's features of 3.15 (`client` dropped), `socket2` and the `getrandom` 0.3 build-dependency as on `dev`. It differs from `dev`'s file only by `libp2p` and `netlink-proto`, which the branch keeps behind the mesh feature. |

mergiraf: the merge printed "Solved 1 conflict" (for `execution_tests.rs`). `git show --remerge-diff` (below) shows that plain git conflicts in `crates/agent-kernel/src/agent/execution/stage.rs`: `dev` moved `if !env.restricted_mesh_turn()` (pruning) into its new `Run::complete`, and the branch had renamed that check `env.policy().restricted`. Under the wrapper the file merged without a conflict, as `dev`'s `complete` with the branch's `env.policy().restricted` (design D3 rule 1; read at `stage.rs:583-602`). `execution_tests.rs` ends equal to the branch's because `dev`'s only edit to it, a new test, was moved (below).

## Work list (`git diff --stat 632b975b0 d0af88356` over the paths of design D3 rule 2): 12 files

| `dev` file | Merged into | State |
|---|---|---|
| `crates/agent-protocol-types/src/session/history.rs` | same | merged and read |
| `crates/agent-runtime/knowledge/execution.md` | `crates/agent-kernel/knowledge/execution.md` | merged and read (it names only items that are in the kernel: `Run::complete`, `SessionActor::queue_late_steer`, `SessionActor::withdraw_steer`, `SteeringInbox::{close_if_empty, withdraw}`) |
| `crates/agent-runtime/src/agent/execution/mod.rs` | `crates/agent-kernel/src/agent/execution/mod.rs` | merged and read |
| `crates/agent-runtime/src/agent/execution/stage.rs` | `crates/agent-kernel/src/agent/execution/stage.rs` | merged and read |
| `crates/agent-runtime/src/agent/execution_tests.rs` | — | **placed by hand in `crates/agent-delegation/src/wait_turn_tests.rs`** (below) |
| `crates/agent-runtime/src/agent/session_actor.rs` | `crates/agent-kernel/src/agent/session_actor.rs` | merged and read; **one test placed by hand in `crates/agent-mesh/src/session_actor_mesh_tests.rs`** (task 3.3) |
| `crates/agent-runtime/src/agent/turn_control.rs` | `crates/agent-kernel/src/agent/turn_control.rs` | merged and read |
| `crates/agent-runtime/src/control/capabilities.rs` | — | **placed by hand** (task 3.2): `crates/agent-protocol-types/src/capabilities.rs`, `crates/agent-kernel/src/agent/handle/ext_methods.rs`, `crates/agent-kernel/src/extension/report.rs`, `crates/agent-kernel/src/control/capabilities.rs`; file deleted |
| `crates/agent-runtime/src/test_utils/mcp_harness.rs` | `crates/agent-kernel/src/test_utils/mcp_harness.rs` | merged and read |
| `crates/agent-services/src/session/history_window.rs` | same | merged and read |
| `crates/agent-session-core/src/client.rs` | same | merged and read |
| `crates/agent-session-core/tests/client_inputs.rs` | same | merged and read |

"Merged and read": `git diff HEAD -- <file>` has exactly the added and removed lines of `git diff 632b975b0 d0af88356 -- <dev file>` (compared sorted), and was read. For `session_actor.rs` the only difference is the moved test.

### `steering_discard` (task 3.2, design D7)

- `ControlFeatureInfo` (`crates/agent-protocol-types/src/capabilities.rs`) has the field after `steering`, with `dev`'s doc comment and `#[serde(default)]`.
- The kernel's base report (`crates/agent-kernel/src/extension/report.rs`) starts it `false`; the contributor that sets `steering = true` (`crates/agent-kernel/src/agent/handle/ext_methods.rs`) sets `steering_discard = true`.
- `dev`'s assertion `wire["features"]["steering_discard"] == true` and its comment are in `capability_is_advertised` (`crates/agent-kernel/src/control/capabilities.rs`), the test that asserts `session_mcp_replace`.
- **The fixtures were not regenerated with the two generators; they were edited.** The generators named in the task write the report of their own composition: the kernel's generator the kernel alone (`--features test-support`), the mesh's the kernel and the mesh. The twelve files hold the report of the old full runtime (task 1.4 of the split change), and the golden tests compare slices of them. Running the mesh generator rewrote eight files without the methods, notifications and features of the extracted packages (auth, recipes, schedules, agents, …), which DEV-251 judgment (4) already recorded for the kernel generator. The kernel generator did not build at that point (the test below). The output was thrown away (`git checkout HEAD -- crates/agent-kernel/tests/fixtures/capabilities`).
- The golden tests at that point failed on two keys, not one: `features.steering_discard` (expected), and `agent.version`, `"0.6.0"` in the files and `"1.1.0"` in the report. `dev`'s version bumps (1.0.0, 1.1.0) arrive in this stage and the kernel's golden test compares the version. So each of the twelve files got exactly two text edits: `"steering_discard": true` after `"steering": true`, and `"version": "0.6.0"` to `"1.1.0"`. `git diff -U0` of the directory: 12 times each of `-"steering": true` / `+"steering": true,` / `+"steering_discard": true` / `-"version": "0.6.0"` / `+"version": "1.1.0"`, nothing else.
- Stage 6 (the 2.0.0 bump) changes `agent.version` again, so it needs the same edit of the twelve files.
- Checked: `cargo t-kernel -E 'test(/capabilit/)'` 13 passed, `cargo t-mesh -E 'test(/capabilit/)'` 12, `cargo t-agent -E 'test(/capabilities_golden/)'` 14, `cargo t-protocol` 144.

### `a_peer_cannot_withdraw_the_owners_steer` (task 3.3, design D3 rule 4)

`dev` put it under `#[cfg(feature = "remote")]` in the session actor's tests. It needs `PeerTurn::test_authority` and `PausedInteractionGrantStore`, which exist only in `querymt-agent-mesh` (`peer_turn.rs`, `session_actor_mesh_tests.rs`), so it does not build in the kernel. It moved to `crates/agent-mesh/src/session_actor_mesh_tests.rs` with its name. The body is `dev`'s, with kernel paths written out (`querymt_agent_kernel::agent::messages::…`, `…::turn_control::…`, `querymt_agent_kernel::acp::protocol::ContentBlock`). Gate 2 prints nothing. `cargo t-mesh -E 'test(/a_peer_cannot_withdraw_the_owners_steer/)'`: 1 passed.

### `a_steer_during_the_run_end_wait_is_accepted_and_applied` (#1300; design D3 rule 4)

`dev` added it to `agent-runtime/src/agent/execution_tests.rs`. Merged textually into `crates/agent-kernel/src/agent/execution_tests.rs`, it did not build (`oneshot` not imported; the kernel's `TestHarness` has no `session_id` field), and with those two lines adapted it **timed out**: the run never ended. On the branch the kernel's harness has no `delegate` tool. The split moved the delegation-wait tests, among them this test's sibling `a_run_ending_after_a_steer_waits_for_its_suspended_delegation` and `test_waiting_for_event_delegation`, to `crates/agent-delegation/src/wait_turn_tests.rs`, whose harness registers `delegate` (task 8.3 of the split change). So the test went there too, with `dev`'s text (`crate::agent::turn_control::` and `crate::acp::protocol::TextContent` written as `querymt_agent_kernel::…`; that harness has `dev`'s `session_id` field and imports `oneshot`). The kernel file is back to the branch's (`git diff HEAD` empty).

The task text expected it in `cargo t-kernel -E 'test(/steer|discard|queued/)'`; it runs in `cargo t-delegation` instead. It passed 25 times out of 25 alone, and in the full `t-delegation`.

### New `pub` kernel items (design D3 rule 6)

`SteeringInbox::close_if_empty`, `SteeringInbox::is_accepting`, `SteeringInbox::withdraw` (`agent/turn_control.rs`), `pub` as on `dev`, next to the type's `pub` `push` and `drain`. Callers: the kernel itself (`execution/mod.rs` the run's close, `session_actor.rs` the steer withdrawal) and the kernel's tests; no other package. `is_accepting` has only test callers, so `pub(crate)` would need a `cfg(test)` on `dev`'s code; `dev`'s text is kept. `scripts/agent-kernel-public-api.txt` gains the three lines (2190 to 2193); `unreachable_pub` is clean (`cl-kernel`).

## Tests of `dev` that arrived

`a_steer_during_the_run_end_wait_is_accepted_and_applied` (`querymt-agent-delegation`), `a_peer_cannot_withdraw_the_owners_steer` (`querymt-agent-mesh`), and the kernel's new tests of `session_actor.rs` and `turn_control.rs` (counted in the name list at stage 6). Session-core: 176 tests (175 before). No test renamed.

## Kernel figures

| | Before | After |
|---|---|---|
| files | 144 | 144 |
| production lines | 48311 | **48543** (`production_lines` set to it; DEV-252 row) |
| public items | 2190 | **2193** |
| test-support items | 167 | 167 |

Per file (production lines, `--measure-file`): `agent/session_actor.rs` 4105 to 4256, `agent/turn_control.rs` 255 to 308, `agent/execution/stage.rs` 697 to 718, `agent/execution/mod.rs` 562 to 567, `extension/report.rs` 78 to 79, `agent/handle/ext_methods.rs` 651 to 652. `test_utils/mcp_harness.rs` 834 to 846 is test support, not in `production_lines`.

## Typeshare

`scripts/generate-types.sh` at `merge-stage-1` (a temporary detached worktree) and on the merged tree: the only difference is the six lines of `steering_discard?: boolean;` and its doc comment, each of which is a line of `oracle/dev-types.ts`.

## Gates (design D5)

macOS, as in stage 1.

| Gate | Command | Result |
|---|---|---|
| 1 | markers `rg` (as stage 1); `git ls-files crates/agent-runtime` | nothing; nothing |
| 2 | `rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src` | first `session_actor.rs:7192` (the steer test); after the move nothing |
| 3 | `cargo check -p querymt-agent -p querymt-agent-mesh --all-targets` with the agent features; then `cargo <alias> --no-run` for all 19 `t-` aliases | no error, no warning (only the macOS linker note "`__eh_frame` section too large"). The first command does not build the kernel's own test target, where the #1300 test failed; the 19-alias build found it (stage 1's gate 3 has the same gap, its kernel suites built every target). |
| 4 kernel | `cargo t-kernel -E 'test(/steer\|discard\|queued/)'`; fmt; `cl-kernel` | 35 passed; clean; clean |
| 4 delegation | `cargo t-delegation -E 'test(/wait_turn_tests/)'`; fmt; `cl-delegation` | 3 passed; clean; clean |
| 4 acp | `cargo t-acp`; fmt; `cl-acp` | 342 passed (1 skipped); clean; clean |
| 4 mesh | `cargo t-mesh -E 'test(/steer\|session_actor/)'`; fmt; `cl-mesh` | 24 passed; clean; clean |
| 4 protocol, services, session-core | `t-protocol`; `cl-protocol`, `cl-services`; session-core with `test-support` (tests, clippy); fmt of each | 144; clean; 176 and clean; clean |
| 5 | `python3 scripts/check-agent-kernel.py` after `production_lines` 48543 and `--write-api` | passed |
| 6 | full `t-kernel`, `t-mesh`, `t-delegation`, `t-acp`, `t-protocol`, `t-services`, `t-core`, `t-providers`, `t-agent` | 1311, 483, 290, 342, 144, 1176, 237, 144, 808 passed. The first full `t-mesh` failed one test, `provider_host_backend::tests::finite_http_chat_reserves_with_known_and_missing_model_metadata` (its local HTTP server: `Transport { kind: Timeout }`), in a run that took 121 s. The file and the HTTP stack are unchanged in this stage; the test passed 15 of 15 alone, and the second full `t-mesh` passed 483 of 483 in 13 s. Recorded as a load timeout. |
| 7 | `cargo hakari verify` | works correctly |

## Commit, remerge diff, CI (task 3.5)

Merge commit `5fce7245f` (parents `7dae26e1c`, `d0af88356`), tagged `merge-stage-2` locally, pushed (`7dae26e1c..5fce7245f`).

`git show --remerge-diff HEAD --stat`:

```
 .../crates/agent-runtime/knowledge/README.md.json  |   52 -
 .../agent-runtime/knowledge/execution.md.json      |  141 -
 Cargo.lock                                         |   85 +-
 crates/agent-delegation/src/wait_turn_tests.rs     |  158 +
 crates/agent-kernel/src/agent/execution/stage.rs   |    6 +-
 .../agent-kernel/src/agent/handle/ext_methods.rs   |    1 +
 crates/agent-kernel/src/agent/session_actor.rs     |   50 -
 crates/agent-kernel/src/control/capabilities.rs    |    2 +
 crates/agent-kernel/src/extension/report.rs        |    1 +
 .../tests/fixtures/capabilities/a-plain.json       |    5 +-
 .../tests/fixtures/capabilities/a-profiles.json    |    5 +-
 .../capabilities/a-workspace-profiles.json         |    5 +-
 .../tests/fixtures/capabilities/a-workspace.json   |    5 +-
 .../tests/fixtures/capabilities/b-plain.json       |    5 +-
 .../tests/fixtures/capabilities/b-profiles.json    |    5 +-
 .../capabilities/b-workspace-profiles.json         |    5 +-
 .../tests/fixtures/capabilities/b-workspace.json   |    5 +-
 .../tests/fixtures/capabilities/c-plain.json       |    5 +-
 .../tests/fixtures/capabilities/c-profiles.json    |    5 +-
 .../capabilities/c-workspace-profiles.json         |    5 +-
 .../tests/fixtures/capabilities/c-workspace.json   |    5 +-
 crates/agent-mesh/src/session_actor_mesh_tests.rs  |   62 +
 crates/agent-protocol-types/src/capabilities.rs    |    5 +
 crates/agent-runtime/src/agent/execution_tests.rs  | 4436 --------------------
 crates/agent-runtime/src/control/capabilities.rs   |  371 --
 crates/workspace-hack/Cargo.toml                   |    6 +-
 .../records/stage-2.md                             |   95 +
 .../changes/merge-runtime-split-into-dev/tasks.md  |   12 +-
 .../deviations.md                                  |    1 +
 scripts/agent-kernel-allowance.json                |    2 +-
 scripts/agent-kernel-public-api.txt                |    3 +
 31 files changed, 394 insertions(+), 5155 deletions(-)
```

Two entries come from `--remerge-diff` merging with plain git, not from hand work: `crates/agent-runtime/src/agent/execution_tests.rs` (4436 deleted; at the default rename threshold plain git does not pair it with the kernel file, the wrapper's `find-renames=30` does) and the 6 lines of `execution/stage.rs` (the conflict mergiraf resolved, above). `Cargo.lock` and `crates/workspace-hack/Cargo.toml` are the D8 regeneration.

CI at `5fce7245f` (`workflow_dispatch`, `-R querymt/querymt`):

| Workflow | Run | Result |
|---|---|---|
| Lint | [50358170075](https://github.com/querymt/querymt/actions/runs/50358170075) | success (formatting, workspace-hack) |
| Test Agent | [50358165027](https://github.com/querymt/querymt/actions/runs/50358165027) | Detect, Clippy, Standalone (upper, lower) success. Tests: `6990 tests run: 6990 passed, 29 skipped` (stage 1: 6981); fails only in the repository-knowledge check with the **same 29 findings** as the baseline (`diff` empty). No failure the baseline does not have. |
