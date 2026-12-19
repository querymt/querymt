# Proposal

## Why

The split of `querymt-agent-runtime` into the kernel and its feature packages is merged with `dev` on `refact/agent-runtime-ext` (PR #1400), and CI is the last thing still shaped by the old layout. `test-agent.yml` already lists the 19 agent packages, but the review of 2026-12-19 found that the structure around it does not hold:

- The repository-knowledge check is a step of the Tests job. When it fails, Test Agent is red although every test passed, and the coverage report and all uploads are skipped. That was the result of every stage of the merge. A change to a selected source file outside `crates/agent*` never runs the check, so `dev` goes red later (`0b9a49849`, `e2aac27a1`).
- Only two jobs in 27 workflows have a timeout. Two test jobs of PR #1400 hung for more than 100 minutes.
- `querymt-recipes` (about 148 tests) and `querymt-agent-session-core` (about 8) are run by no workflow, and a change to either triggers no test of the agent packages that depend on them.
- The path filters are written by hand and have drifted from the dependency graph (`crates/provider-common` selects the kernel, which no longer depends on it; a change under `crates/agent/examples` does not select `querymt-agent-middleware`, whose tests read those files).
- Nothing can be a required check: eight workflows use workflow-level `paths:`, so they do not report when skipped, and no job aggregates the result.
- Five checks of the final gates of the merge were run by hand because no workflow runs them.
- The package list is repeated in about eight places, the feature list in three.

The user decided on 2026-12-19 that PR #1400 lands only after CI is restructured, the knowledge evidence is acknowledged, and everything is green.

## What Changes

- **One entry workflow, `ci.yml`**, for pull requests, pushes to `dev` and `main`, and manual runs. One `changes` job decides what runs. The existing test workflows become reusable workflows that `ci.yml` calls. One final job, **`CI`**, reports the result of the run and is the single check to require.
- **The selection is derived from the workspace's dependency graph** (`cargo metadata`), not from hand-written path lists. A new script replaces `scripts/ci-agent-affected.sh` and the `paths:` filters of the sibling workflows. A small data file holds what the graph cannot know: non-package inputs, tests that read another package's files by path, and the standalone checks per package.
- **`querymt-recipes` and `querymt-agent-session-core` are tested** in the agent job, and changes to them select the packages that depend on them.
- **The repository-knowledge check becomes its own job**, selected by the corpus itself (the globs of `.qmt/knowledge.toml`, `.qmt/**`, and the tool's sources) and run on every push to `dev` and `main`. It blocks: a pull request that changes a selected file and leaves stale evidence fails `CI` (the user's decision of 2026-12-19). Coverage no longer depends on it.
- **Checks that ran only by hand run on `dev`, `main` and manual runs**: `cargo check -p querymt-mobile-ffi`, the root's test without the mesh feature, the wasm32-wasip1 build of `qmt-openai`, type generation (`scripts/generate-types.sh`), and the architecture boundary (`scripts/arch-boundary.py`). `scripts/count-test-support.py` runs on every pull request next to the kernel boundary check.
- **Every job of every workflow gets a timeout**, and network-only steps get a step timeout.
- **Cargo runs with `--locked`** in every test workflow, except after `cargo hakari disable`.
- **One coverage upload step** replaces the 19 copies.
- **Fewer network failures**: cargo retry settings in the shared setup action, an explicit dependency fetch before `cargo hakari disable`, and `mike` installed from a pinned archive instead of an unpinned git clone.
- **A consistency check** fails CI when the agent packages, the cargo aliases, the Codecov flags and the data file disagree.
- New cargo aliases `t-session-core`, `cl-session-core`, `t-recipes`, `cl-recipes`.
- `AGENTS.md`, the OpenSpec project context and the gpui development note describe the new CI.

No Rust source changes. Nothing here is **BREAKING**: no public Rust API, configuration key, hook or middleware behaviour, ACP or provider wire shape, plugin contract, database schema, Python binding or typeshare type changes.

## Non-goals

- **Branch protection.** The user sets it. This change delivers the check to require (`CI`, next to the existing `Regenerate workspace-hack`).
- **Acknowledging the knowledge evidence.** That is the last step of `split-runtime-into-kernel-and-extensions` and follows this change, because this change edits files the corpus selects (`.github/workflows/test-gpui.yml`). Until then the new knowledge job fails on PR #1400 with the 29 known findings.
- **Landing PR #1400** and merging later `dev` commits (#1405 so far). That stays task 8.7 of `merge-runtime-split-into-dev`.
- **Moving the knowledge tool** out of `crates/agent/examples/repository_knowledge.rs`. The knowledge job builds `querymt-agent` for it; a lighter home is a follow-up.
- **Splitting the agent tests into one job per package.** The kernel is still the hub: a change to it or below it selects everything, and separate jobs would rebuild the same dependencies.
- **Gating releases and nightlies on CI.** `release.yml` and `nightly.yml` get timeouts only.
- **Tests for other scripts** (`scripts/recipes/test_*.py` run in no workflow) and the clippy gaps noted as `FIXME` in `test-support-crates.yml` and `test-querymt-remote.yml`.
- **`test-native-abi-extended.yml`, `test-providers-native.yml`, the publish, release, nightly and build workflows**: they keep their own triggers and get timeouts only.

## Capabilities

### New Capabilities

None. This is a tooling change with no spec-level behavior; `.openspec.yaml` sets `skip_specs: true`.

### Modified Capabilities

None.

## Impact

- **Workflows**: new `.github/workflows/ci.yml`, `knowledge.yml`, `extended.yml`; `test-agent.yml`, `lint.yml`, `test-gpui.yml`, `test-qmacp.yml`, `test-querymt.yml`, `test-querymt-remote.yml`, `test-support-crates.yml`, `test-providers.yml`, `test-python-packages.yml`, `nix.yml`, `test-native-abi.yml` become reusable (called by `ci.yml`, still runnable by hand); every other workflow gets timeouts; `.github/actions/rust-setup/action.yml` gets retry settings.
- **Scripts**: new `scripts/ci-changes.py`, `scripts/ci-areas.json`, `scripts/test_ci_changes.py`; `scripts/ci-agent-affected.sh` is removed.
- **Configuration**: `.cargo/config.toml` (four aliases), `codecov.yml` (two flags), `docs/requirements.txt` (`mike` pinned).
- **Documentation**: `AGENTS.md`, `openspec/config.yaml` (project context), `crates/querymt-gpui/knowledge/development.md`, `scripts/README.md`.
- **Cargo packages**: no package's code changes and no feature flag's code changes. Newly tested in CI: `querymt-recipes`, `querymt-agent-session-core`. Newly built in CI on `dev` and `main`: `querymt-mobile-ffi`, `qmt-openai` for wasm32-wasip1, `querymt-agent` with `dashboard-server,oauth` (no `remote`).
- **Contributors**: a pull request that changes a file the knowledge corpus selects must update the evidence in the same pull request. Check names change (`Test Agent / Tests` becomes a job of `CI`), so any saved links or required checks by the old names stop matching.
- **Runner time**: the knowledge job is a separate build of `querymt-agent` (measured in the tasks); the extended job set runs on pushes to `dev` and `main`, not on pull requests.
