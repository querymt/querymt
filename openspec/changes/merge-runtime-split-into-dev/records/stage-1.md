# Stage 1: merge `632b975b0` (#1342)

Merge base `cdf36c9d1`; the branch side was `b2343fa8d`. Command: `tools/gm merge --no-ff --no-commit -X find-renames=30 632b975b0`.

## Conflicts

| File | Kind | Resolution |
|---|---|---|
| `.qmt/knowledge/evidence/crates/agent-runtime/knowledge/README.md.json` | modify/delete | stays deleted (design D8) |
| `.qmt/knowledge/evidence/crates/agent-runtime/knowledge/delegation.md.json` | modify/delete | stays deleted (design D8) |
| `.qmt/knowledge/evidence/crates/agent-runtime/knowledge/execution.md.json` | modify/delete | stays deleted (design D8) |
| `CHANGELOG.md` | content, 2 hunks, both with an empty base (both sides added entries under "Unreleased") | union: the branch's entries, then `dev`'s. The final form of design D8 is built in stage 6 (task 7.3). |

mergiraf: no Rust file conflicted, so the driver resolved nothing in this stage.

Not conflicted, unlike the preview of the `dev` tip: `crates/agent-worktree/src/lib.rs` (its `dev` edit is in a later step), `crates/workspace-hack/Cargo.toml`.

`Cargo.lock` (design D8): `dev`'s side plus `cargo metadata` gives a file identical to git's automatic merge (`diff` empty), so the merged lock is `dev`'s resolution plus the branch's packages.

## Work list (`git diff --stat cdf36c9d1 632b975b0` over the paths of design D3 rule 2): 8 files

| `dev` file | Merged into | State |
|---|---|---|
| `crates/agent-runtime/src/agent/execution/tool_calls.rs` | `crates/agent-kernel/src/agent/execution/tool_calls.rs` | **resolved by hand**: merged without a conflict, did not compile (see below) |
| `crates/agent-runtime/src/auth/service/account.rs` | `crates/agent-providers/src/auth/service/account.rs` | merged and read |
| `crates/agent-runtime/knowledge/delegation.md` | `crates/agent-delegation/knowledge/delegation.md` | merged and read; **edited by hand**: the paths of `dev`'s paragraph given as crate paths, as the rest of the note does |
| `crates/agent-services/src/export/atif.rs` | same | merged and read |
| `crates/agent-services/src/worktree/integrate.rs` | same | merged and read |
| `crates/agent-services/src/worktree/service.rs` | same | merged and read |
| `crates/agent-session-core/src/client.rs` | same | merged and read |
| `crates/agent-session-core/tests/runs.rs` | same | merged and read |

"Merged and read": `git diff HEAD -- <file>` has exactly the added and removed lines of `git diff cdf36c9d1 632b975b0 -- <dev file>` (compared sorted), and was read.

### `tool_calls.rs`: the acceptance review reads the workspace service from the tool state

`dev`'s `accept_review` took `&AgentConfig` and called `config.workspace_service()`. On the branch the kernel's context is `KernelContext`, which has no workspace service: the service belongs to the worktree extension (`querymt-agent-worktree`). The extension registers it as tool state (`b.tool_state(service.clone())`, `crates/agent-worktree/src/lib.rs`, `Arc<WorkspaceService>`), and the kernel puts that state into every tool context it builds (`.with_extensions(config.turn_ports.load().tool_state().clone())`). The `accept_delegation_result` tool reads `Arc<WorkspaceService>` from there.

So `accept_review` takes `&KernelContext` and reads the same entry: `config.turn_ports.load().tool_state().get::<Arc<crate::worktree::WorkspaceService>>()`. Everything else is `dev`'s text. The prompt has a review exactly when the tool has a service to accept with. No new kernel item, no reference to the worktree package (the kernel already names `crate::worktree::WorkspaceService`, the services type).

`dev` has no test of the `acceptReview` meta on the prompt (its test is `the_acceptance_preview_lists_the_result_and_changes_nothing`, of the service). This adaptation is checked by the compile pass and by reading, not by a test.

## Tests of `dev` that arrived

Four of the 107 names of `records/baseline.md` ran in this stage: `a_stuck_read_is_reported_and_left_running` (`querymt-agent-providers`), `prompt_tokens_include_cache_read_and_cached_tokens_report_it`, `token_totals_saturate_instead_of_overflowing`, `the_acceptance_preview_lists_the_result_and_changes_nothing` (`querymt-agent-services`). A fifth, `a_prompt_failed_after_its_echo_carries_its_id_again`, is in `querymt-agent-session-core` (no `t-` alias, not in the name list) and passed. No test was renamed.

## Kernel figures

| | Before | After |
|---|---|---|
| files | 144 | 144 |
| production lines | 48259 | **48311** (`production_lines` set to it; DEV-252 row) |
| public items | 2190 | 2190 (`--write-api`: no change to either list) |
| test-support items | 167 | 167 |

The only kernel file that changed: `agent/execution/tool_calls.rs` 2144 to 2196 (+52; `dev`'s net +45 and 7 of the adaptation).

## Gates (design D5)

macOS: the `zbus-secret-service` and `systemd-credentials` paths are compiled out; CI on Linux covers them.

| Gate | Command | Result |
|---|---|---|
| 1 | `rg -n '^(<<<<<<<\|\|\|\|\|\|\|\|>>>>>>>)( \|$)' --glob '!openspec/**' --glob '!*.md'`; `git ls-files crates/agent-runtime` | both print nothing |
| 2 | `rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src` | nothing |
| 3 | `cargo check -p querymt-agent --all-targets --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote --keep-going` | first: 1 error (`AgentConfig` in `tool_calls.rs`); after the fix: no error, no warning |
| 4 services | `cargo t-services -E 'test(/worktree\|atif/)'` (task filter `worktree` widened by `atif`, a work-list file); `cargo fmt -p querymt-agent-services -- --check`; `cargo cl-services` | 372 passed, 807 skipped; fmt clean; clippy clean |
| 4 session-core | `cargo nextest run -p querymt-agent-session-core --features test-support`; fmt; `cargo clippy -p querymt-agent-session-core --all-targets --features test-support -- -D warnings` | 175 passed; clean; clean (without `test-support` three test files do not build; CI checks this package through `querymt-gpui`) |
| 4 kernel | `cargo t-kernel -E 'test(/permission\|approval\|accept\|tool_call/)'`; fmt; `cargo cl-kernel` | 100 passed, 1213 skipped; clean; clean |
| 4 providers | `cargo t-providers -E 'test(/account/)'`; fmt; `cargo cl-providers` | 15 passed, 129 skipped; clean; clean |
| 4 worktree | `cargo t-worktree`; fmt; `cargo cl-worktree` | 38 passed; clean; clean |
| 5 | `python3 scripts/check-agent-kernel.py` (after `production_lines` 48311 and `--write-api`) | passed |
| 6 | `cargo t-agent --no-run`; full `cargo t-services`, `t-kernel`, `t-providers`, `t-worktree`, `t-delegation` | builds; 1175, 1305 (8 skipped), 144, 38, 289 passed (delegation: 2 tests flagged LEAK, `claim_error_does_not_fail_running_winner` and `interrupted_stream_keeps_partial_usage_and_stays_uncertain`, which nextest reports without failing them) |
| 7 | `cargo hakari verify` | works correctly |

## Commit, remerge diff, CI (task 2.3)

Merge commit `8d3e76615` (two parents: `b2343fa8d`, `632b975b0`), tagged `merge-stage-1` locally, pushed (`ab69d353f..8d3e76615`).

`git show --remerge-diff HEAD --stat` (what was done by hand):

```
 .../crates/agent-runtime/knowledge/README.md.json  |  52 --------
 .../agent-runtime/knowledge/delegation.md.json     | 105 ---------------
 .../agent-runtime/knowledge/execution.md.json      | 141 ---------------------
 CHANGELOG.md                                       |   6 -
 crates/agent-delegation/knowledge/delegation.md    |   8 +-
 .../agent-kernel/src/agent/execution/tool_calls.rs |  13 +-
 .../records/stage-1.md                             |  74 +++++++++++
 .../changes/merge-runtime-split-into-dev/tasks.md  |   6 +-
 .../deviations.md                                  |   1 +
 scripts/agent-kernel-allowance.json                |   4 +-
 10 files changed, 97 insertions(+), 313 deletions(-)
```

CI at `8d3e76615` (`workflow_dispatch`, `-R querymt/querymt`):

| Workflow | Run | Result |
|---|---|---|
| Lint | [50345207387](https://github.com/querymt/querymt/actions/runs/50345207387) | success (formatting, workspace-hack) |
| Test Agent, attempt 1 | [50345202387](https://github.com/querymt/querymt/actions/runs/50345202387) | failure: Tests `6981 run, 6980 passed, 1 failed`; the test step stopped, so the knowledge check did not run |
| Test Agent, attempt 2 (`gh run rerun --failed`) | same run | Tests: `6981 tests run: 6981 passed, 29 skipped`; fails only in the repository-knowledge check with the **same 29 findings** as the baseline (`diff` with `records/baseline-knowledge-findings.txt` empty). Detect, Clippy, Standalone (upper, lower) success. |

6981 = the baseline's 6977 + the four `dev` tests of this stage. Attempt 2 has no failure that the baseline does not have.

**The attempt-1 failure is a defect older than this merge, not caused by it.** (Corrected after stage 3; the first version of this paragraph called it a race between two writes.) `querymt-agent runtime_tests::handle::remote_ext::session_fork_of_a_remote_hosted_source_is_forked_by_the_owner` failed at `crates/agent/src/runtime_tests/handle/remote_ext.rs:2543`, "the bookmark carries the owner's creation time": bookmark `1797614125`, owner `1797614124`.
- The owner writes the fork's `created_at` once (one `INSERT` with one `now`, `crates/agent-sqlite/src/session/sqlite_storage/session_store.rs`) and returns it in `ForkRemoteSessionResponse`.
- The viewer's fork path (`crates/agent-mesh/src/handle/remote_sessions.rs`, `fork_remote_session`) first attaches the fork through the handoff path, which builds a new bookmark with `fallback_created_at: None` (`crates/agent-mesh/src/handle/remote_connect.rs`, the `options.handoff` branch), so `build_connect_bookmark` takes the viewer's clock; the attach saves it. The fork path then sets `bookmark.created_at` to the owner's time and saves again, but `save_remote_session_bookmark` is an upsert that keeps `created_at` from the first insert (by design: "never overwrite the original creation time"). The second write's time is dropped.
- So a remote fork's bookmark always carries the viewer's attach time, not the owner's; the test passes only when both clocks read the same second. Not a race: it is deterministic up to the clock. `dev`'s tip `4767bd2ef` has the same code.
- Fix (a separate pull request against `dev`, not this merge): pass the fork response's `created_at` into the attach as its fallback creation time (for example a field of `RemoteConnectOptions` next to `fork_origin`); the later overwrite of `created_at` is then not needed.
- Stage 1 changed none of these files: `git diff --stat ab69d353f merge-stage-1 -- crates/agent-mesh crates/agent-sqlite crates/agent-kernel/src/session crates/agent-kernel/src/agent/handle crates/agent/src crates/querymt-remote` is empty.
- Locally at `8d3e76615` the test passed 41 times out of 41 (`cargo t-agent -E 'test(=…)'`), and it passed in the CI re-run.
- Not fixed here (it is not a defect of the merge, and the proposal adds no behaviour); reported to the user as a follow-up. If it recurs in a later stage's CI, the run is re-run once and the recurrence is recorded.
