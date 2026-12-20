# Runs and measurements

Entries are added as the tasks produce them. Local measurements say so.

## 3.3 Codecov CLI

- Version `v11.3.2` (latest release of `codecov/codecov-cli` on 2026-12-20, `gh api repos/codecov/codecov-cli/releases/latest`).
- Download `https://cli.codecov.io/v11.3.2/linux/codecov` (18,466,776 bytes), SHA-256 `8e1bfb71661378530f6ea21e82b414095899e565cbb4cf555c613064be17b973`: computed locally with `shasum -a 256` and equal to the published `https://cli.codecov.io/v11.3.2/linux/codecov.SHA256SUM`.

## 4.3 Knowledge executable (local, macOS)

- Build command (the features are those of the `t-agent` alias, from `ci-changes.py agent-plan --packages '["querymt-agent"]'`): `cargo build --locked -p querymt-agent --example repository_knowledge --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`. Warm cache: 24.9 s.
- Debug executable 73,454,664 bytes; after `strip -S` (macOS; the workflow uses `strip --strip-debug` on Linux) 69,324,224 bytes. macOS keeps debug information in the object files, so this is not the Linux size; the Linux size is in the first run (8.1).
- `repository_knowledge --root . check` on the stripped executable: 18 `evidence_changed` warnings, exit 1 - the 18 of `records/baseline.md` (owner #1419; 8 in `crates/agent-services/knowledge/sessions.md`, 10 in `crates/agent/knowledge/profiles.md`). The edits of this change so far touch no file of the corpus, so there are no others.
- The acknowledge commands the job prints, from the same executable (first three of 18):

```
repository_knowledge acknowledge 'crates/agent-services/knowledge/sessions.md' --record 'section:["Session storage and history","Where a session lives"]' --apply
repository_knowledge acknowledge 'crates/agent-services/knowledge/sessions.md' --record 'section:["Session storage and history"]' --apply
repository_knowledge acknowledge 'crates/agent-services/knowledge/sessions.md' --record 'section:["Session storage and history","Providers"]' --apply
```

- `python3 scripts/ci-changes.py knowledge-key` on the tree at `5d0b8f4a5` (the base of the key, `HEAD`): `knowledge-bin-v1-local-local-72f19ff8e931f399`, the same on two calls.

## 5.1 to 5.3 Extended set (local, macOS)

- `cargo check --locked -p querymt-mobile-ffi`: passes (23 warnings of its own; not `-D warnings`).
- `cargo nextest run --locked --profile ci -p querymt-agent --lib --tests --features dashboard-server,oauth -E 'test(/mesh_section_in_a_build_without_the_mesh_feature/)'`: 1 passed, 679 skipped.
- `cargo build --locked -p qmt-openai --release --target wasm32-wasip1`: passes (20 s warm).
- `scripts/generate-types.sh` with `typeshare-cli 1.13.4` (`cargo install --locked --version 1.13.4 typeshare-cli`, 15 s): writes `target/generated/types.ts`, 104,378 bytes, 3,678 lines.
- Boundary: `rust-analyzer scip crates/{agent-kernel,agent-mesh,agent-scheduler,agent}` in parallel (about 4 min each; all four exit 0), then `scripts/arch-boundary.py --dir target/scip-ci --expect-zero 'kernel->mesh' --expect-zero 'kernel->root' --expect-zero 'kernel->scheduler' --expect-zero 'mesh->*' --expect-zero 'scheduler->*'` with `protobuf==7.36.2` (the version `scripts/scip_pb2.py` was generated with): exit 0, and "references without a D1 edge: 78", all `kernel -> testkit`, the one edge `records/stage-3.md` expects.

## 6.2 Network settings (local, macOS)

- `.cargo/config.toml` has `[net] retry = 10` and `git-fetch-with-cli = true`.
- `cargo fetch --locked` after removing the `kimi-auth` git dependency's database and checkout from `~/.cargo/git` (`db/kimi-auth-ad4c2ea5a80b65c7`, `checkouts/kimi-auth-ad4c2ea5a80b65c7`): "Updating git repository `https://github.com/querymt/kimi-auth`", exit 0, checkout `6efe8f2` restored (1 s). The first run, with only the database removed, also succeeded.
- `mike` is pinned to the head commit of `squidfunk/mike` on 2026-12-20, `c6935e99fd13a3a4e752393febf08f69940e337c` ("Bump version to 2.2.0+zensical-0.1.2", 2026-12-17): `docs/requirements.txt` has `mike @ https://github.com/squidfunk/mike/archive/c6935e99fd13a3a4e752393febf08f69940e337c.zip`.
- In a fresh virtual environment (Python 3.15; the docs workflows use 3.11, which is not installed here, and `zensical` has no distribution for Python 3.9) `pip install -r docs/requirements.txt` succeeds and `mike --version` prints `mike 2.2.0+zensical-0.1.2` (with `zensical 0.1.7`).

## 6.1 Timeouts

`scripts/ci-changes.py check` reports no missing timeout in any workflow; its only finding is `.github/workflows/ci.yml`, which task 7.2 creates. `actionlint` over `.github/workflows` is clean with `.github/actionlint.yaml`, which ignores per file the findings that were in the workflows before this change (the `freebsd` runner label of `build.yml`; shellcheck `SC2086`, `SC1090`, `SC2181`, `SC2076`, `SC2337` in five files; the `actions-rs/toolchain@v1` runner notice of `publish-providers.yml`): at `HEAD` the same five files report 5, 7, 2, 3 and 2 findings.

## 3.5 `test-agent.yml` by hand on `chore/refactor_ci` (commit `f8a5de2bc`)

Run 50591631790 (`workflow_dispatch`, 2026-12-20 06:32 to 06:47 UTC, 14 min 50 s): <https://github.com/querymt/querymt/actions/runs/50591631790>.

| Job | Result | Duration |
|---|---|---|
| Plan | success | 7 s |
| Kernel boundary | failure | 29 s |
| Clippy | failure | 6 min 7 s |
| Standalone (lower) | success | 9 min 32 s |
| Standalone (upper) | success | 14 min 24 s |
| Tests | success | 14 min 37 s |

- **`plan` lists 21 packages** (the 19 of the old `PKGS`, `querymt-agent-session-core`, `querymt-recipes`); the standalone matrix, the test arguments and the upload list come from it.
- **Kernel boundary fails with #1419's one-line overrun** (`kernel production lines: 49644 exceed the budget 49643`), and Clippy, both Standalone jobs and Tests ran regardless (the decoupling of design D3): the old `detect` job skipped them. "Count what test-support compiles" ran and passed after it.
- **Standalone and Tests succeed.** Tests: nextest `7402 tests run: 7402 passed, 30 skipped` (264 s of tests; doctests 31 s). The count of 1.1 is 7079 passed, 29 skipped (run 50461798218 on `dev`); `querymt-agent-session-core` adds 176 and `querymt-recipes` 147 (1 skipped), 7079 + 176 + 147 = 7402, so #1419 adds none.
- **Clippy fails, and the failure is #1419's.** `error: this block is too nested` (`clippy::excessive_nesting`) at `crates/agent-services/src/tools/builtins/shell.rs:950`, in `shell_with_pending_identity`, which is `#[cfg(target_os = "linux")]`: macOS never compiles it, so `cargo cl-services` and the whole CI clippy command (`cargo clippy --locked <21 packages> --all-targets --features ... -- -D warnings`, 1 min 3 s) pass locally. `crates/agent-services/clippy.toml` (`excessive-nesting-threshold = 6`) and the lint attributes in `crates/agent-services/src/lib.rs` are not on `origin/dev` (`git show origin/dev:crates/agent-services/clippy.toml` fails); `shell.rs` is not in #1419's commit `8f9b443da`. Reported on #1419: <https://github.com/querymt/querymt/pull/1419#issuecomment-7882183136>. The old workflow never showed it: Clippy was skipped when the kernel check failed (run 50512915414).
- **The upload step logs 21 uploads** (`uploads: 21`, one line per flag, every flag of the 19 + `agent-session-core` + `recipes`). Codecov (`https://api.codecov.io/api/v2/github/querymt/repos/querymt/report/?sha=<sha>`, `totals.sessions`): 32 sessions for `f8a5de2bc`, 30 for the `dev` commit `935804c72` of 1.1: the two new flags.
- **Step durations** (the `Fetch dependencies` step is new): `cargo fetch --locked` 117 s (lower) and 103 s (upper); `Disable workspace-hack` 2 s and 1 s (the three minutes it took before were its own fetch). By the rule of D6 (three times the longest, rounded up to a multiple of 5, at least 10) both step timeouts stay at 10 minutes.
- Codecov CLI of 3.3 downloaded and passed its checksum on a Linux runner (step "Upload coverage", 72 s).

## 8.1 and 8.2 The pull request, #1428 (against `chore/clippy_flags`)

<https://github.com/querymt/querymt/pull/1428>.

**First push** (run 50593833941, `675cc933d`, opened 2026-12-20 06:57 UTC): started `CI`, `Documentation Preview` and `Renovate hakari` and no other workflow, as expected. Every selected job succeeded except `Kernel boundary`, `Agent / Clippy` (both #1419's, see 3.5) and `Knowledge`, which failed in 6 seconds on a mistake of this change's `knowledge.yml`: it read the features from the standard output of `agent-plan`, which writes to `$GITHUB_OUTPUT` on a runner. Fixed in `9a830b60d` (the step reads the file; the save step also runs only after a restore).

**Second push** (run 50595969028, `9a830b60d`), the blocking path:

- The plan table is in the log of `Changes` and in its step summary: `agent` (shared input `.cargo/config.toml`), `gpui`, `nix`, `providers`, `python`, `qmacp`, `querymt`, `remote`, `support` (the same), `native-abi` (`path: .github/workflows/test-native-abi.yml`), `knowledge` (`knowledge tool or data: .github/workflows/knowledge.yml`), `lint` (every run); `extended` no (not run on pull requests). 21 agent packages. (The log line was added in `a9dc64c70`; the table of the run above is from run 50598248051.)
- Every selected job succeeded except `Knowledge`, `Agent / Kernel boundary` (`kernel production lines: 49644 exceed the budget 49643`) and `Agent / Clippy` (`this block is too nested` in `crates/agent-services/src/tools/builtins/shell.rs`, `#[cfg(target_os = "linux")]`); the last two are #1419's, reported there. `Agent / Tests`, both `Standalone` jobs and every other area passed.
- `CI` failed and named the jobs: `CI failed: agent (failure), knowledge (failure)`.
- `Knowledge` **missed** the cache (`Cache not found for input keys: knowledge-bin-v1-ubuntu26-X64-8750587124ea1c99`; this change edits `.cargo/config.toml`), set Rust up (6 s), built (`Finished dev profile in 8m 03s`), saved the executable (82,243,832 bytes after `strip --strip-debug`; `Cache saved with key: knowledge-bin-v1-ubuntu26-X64-8750587124ea1c99`) and ran `check`: 42 `evidence_changed` findings, exit 1 = the 18 of #1419 (8 in `crates/agent-services/knowledge/sessions.md`, 10 in `crates/agent/knowledge/profiles.md`) and 24 in `crates/querymt-gpui/knowledge/development.md`, which this change's edits made stale. The job took 8.4 min.
- After this push `Test Native Providers` and `Test native plugin ABI (extended)` also started (their own `pull_request` triggers with `types: [labeled, synchronize, reopened]`, which the proposal leaves alone); their jobs were skipped (no label), `Documentation Preview` and `Renovate hakari` as before.
- Job durations (min): Changes 0.2, Plan 0.1, Kernel boundary 0.5, Clippy 7.5, Standalone lower 9.8, Standalone upper 14.6, Tests 15.7, Knowledge 8.4, CI 0.1.

**Acknowledgement push** (run 50598248051, `095690396`, 2026-12-20 07:48 UTC; the push changes only `.qmt/knowledge/evidence/crates/querymt-gpui/knowledge/development.md.json`). Before it, each of the 24 records was read against the changed sources: `test-gpui.yml` lost its triggers, paths and concurrency block and gained `workflow_call`, timeouts and the `dashboard_embed` input; the note's CI paragraph was rewritten for that; the other records (web build, `driver,hot-patch`, lavapipe, `dashboard-embed`, wasm-bindgen pin) describe steps that did not change. 24 of the 25 records of the note were stale, so no `--whole-document`: `repository_knowledge acknowledge crates/querymt-gpui/knowledge/development.md --record <key> ... --apply` (24 keys).

- `Knowledge` **hit** the cache (`Cache hit for: knowledge-bin-v1-ubuntu26-X64-8750587124ea1c99`), set up no Rust toolchain and compiled nothing: the job took 11 s (checkout 3 s, restore 1 s, `check` 5 s), against 8.4 min on the miss.
- `check` reported only the 18 findings of #1419 (none of this change's).
- `CI` failed with `agent (failure), knowledge (failure)`: `Kernel boundary`, `Clippy` and the 18 records are #1419's. **The last part of 8.2 (a green `CI` after the base has #1419's fixes) is not done**: #1419 is open and unfixed, and fixing it is outside this change (proposal.md, Non-goals).

## 5.5 and 8.3 The extended set, by label (run 50608124061, `0d46c48da`)

<https://github.com/querymt/querymt/actions/runs/50608124061>, started 2026-12-20 09:33 UTC by adding the label `extended` to #1428 (the push before it started a run whose `Decide` found no label; adding the label cancelled it by the concurrency group).

| Job | Result | Duration |
|---|---|---|
| Decide | success | 2 s ("extended set: true (the pull request has the label extended)") |
| Extended / wasm32-wasip1 plugin and TypeScript types | success | 3 min |
| Extended / Builds (mobile-ffi, root without mesh) | success | 10 min 48 s |
| Extended / Architecture boundary | success | 33 min 15 s |

- `Index the crates` (one `rust-analyzer scip` after the other) took 33 min 12 s; `Check the boundary` exited 0. The first manual run (`ci.yml` run 50600475955), with four indexers in parallel, ended with "The runner has received a shutdown signal" after 9 min; sequential indexing is what made it pass.
- `scripts/generate-types.sh` wrote `target/generated/types.ts` with 3,678 lines on the runner, the same as the local run (4.3).
- The `decide` script answered as expected in eight cases against a stub `gh` (manual, labelled pull request, push to a labelled pull request, another label added, no label, schedule with `dev` moved, unchanged and without an earlier run). The lookup of the schedule case, `gh run list --workflow <file> --event schedule --branch dev --status success --limit 1 --json headSha --jq '.[0].headSha // ""'`, returns an empty string and exit 0 against the real API. **The scheduled path itself has not run**: a schedule starts only from the default branch, so its first run is the night after this change reaches `dev`.
- Timeouts by the rule of D6 (three times the duration, rounded up to a multiple of 5, at least 10): `builds` 35, `wasm-types` 10, `boundary` 100 (the 60 it had left a margin of 1.8 on a run that was cold in the registry cache).
- The label was removed again before the push that carries these timeouts, so that push does not repeat a 33-minute run.

## Green `CI` (task 8.2)

**Run 50614651233** (<https://github.com/querymt/querymt/actions/runs/50614651233>, `4b212858b`, pushed 2026-12-20 about 10:40 UTC): conclusion **success**, check `CI` passes. This is the first run with #1419's three failures fixed on this branch (user's decision of 2026-12-20, design D10): `Agent / Clippy` passes (the Linux-only `excessive_nesting` of `shell.rs` is gone), `Agent / Kernel boundary` passes (49643 lines, budget 49643), `Knowledge / Repository knowledge` passes (no findings; the 18 records and the gpui `Commands` record are acknowledged in `9f055d2d8`).

- **One rerun.** `Agent / Tests` failed on its first attempt: `querymt-agent::it root_mesh_tests::remote_member_activity_reaches_the_parents_client`, "the child's event arrives on the root's fanout: Elapsed" after the 10 s the test waits (`crates/agent/tests/it/root_mesh_tests.rs:296`), 1 failure of 7402. Nothing in this change touches the mesh or that test; the same test passed in run 50598248051. `gh run rerun --failed` passed it (18 min). Reported here as a flaky test of the base; not fixed.
- Job durations (s): Changes 12, Agent Plan 9, Kernel boundary 31, Clippy 356, Standalone lower 346, upper 588, Tests 1063 (the rerun), Knowledge 461 (a miss: this push changes `scripts/ci-changes.py`, so the key changed; the build is the 7.7 minutes), Lint formatting 21, workspace-hack 119, GPUI Clippy 278, Tests 411, Web build 571, Dashboard embed 349, querymt Clippy 259, Tests 311, qmacp 272 and 325, remote 267 and 276, support 254 and 332, providers 132 to 151, Python 370 and 554, native ABI 302, Nix 18 and 316, CI gate 6.
- No extended job is in the run (`ci.yml` has none).
- **The knowledge hit path** (an acknowledgement-only push restoring the executable) is shown by run 50598248051: 11 s.
