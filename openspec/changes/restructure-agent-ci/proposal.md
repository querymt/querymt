# Proposal

## Why

The split of `querymt-agent-runtime` into the kernel and its feature packages landed on `dev` with PR #1400 (merged 2026-12-19, 06:33 UTC) under the old CI. `test-agent.yml` already lists the 19 agent packages, but the review of 2026-12-19 found that the structure around it does not hold, and the merge and the next pull request showed it:

- The repository-knowledge check is a step of the Tests job. When it fails, Test Agent is red although every test passed, and the coverage report and all uploads are skipped. That was the result of every stage of the merge and of the first push of #1400 to `dev` (run 50454997019, failed only in "Check repository knowledge corpus"; fixed by `07f499b47`, which acknowledged the evidence). A change to a selected source file outside `crates/agent*` never runs the check, so `dev` goes red later (`0b9a49849`, `e2aac27a1`).
- The kernel boundary check is a step of the job that selects the packages. On PR #1419 it fails by one line (run 50512915414: 49644 production lines against a budget of 49643), and with it Clippy, both Standalone jobs, Tests and the knowledge check are skipped: the pull request shows one red job and no agent test result.
- Only two jobs in 27 workflows have a timeout. Two test jobs of PR #1400 hung for more than 100 minutes.
- `querymt-recipes` (about 148 tests) and `querymt-agent-session-core` (about 8) are run by no workflow, and a change to either triggers no test of the agent packages that depend on them.
- The path filters are written by hand and have drifted from the dependency graph (`crates/provider-common` selects the kernel, which no longer depends on it; a change under `crates/agent/examples` does not select `querymt-agent-middleware`, whose tests read those files).
- Nothing can be a required check: nine workflows use workflow-level `paths:`, so they do not report when skipped, and no job aggregates the result.
- Five checks of the final gates of the merge were run by hand because no workflow runs them.
- The package list is repeated in about eight places, the feature list in three.

## What Changes

- **One entry workflow, `ci.yml`**, for pull requests, pushes to `dev` and `main`, and manual runs. One `changes` job decides what runs. The existing test workflows become reusable workflows that `ci.yml` calls. One final job, **`CI`**, reports the result of the run and is the single check to require.
- **The selection is derived from the workspace's dependency graph** (`cargo metadata`), not from hand-written path lists. A new script replaces `scripts/ci-agent-affected.sh` and the `paths:` filters of the sibling workflows. A small data file holds what the graph cannot know: non-package inputs, files a package reads outside its own directory, and the standalone checks per package. A test scans the tree for such reads (`include_str!`, `include_bytes!`, `#[path]`, `CARGO_MANIFEST_DIR` joins) and fails when one is missing from the data file.
- **`querymt-recipes` and `querymt-agent-session-core` are tested** in the agent job, and changes to them select the packages that depend on them.
- **The repository-knowledge check becomes its own job**, selected by the corpus itself (the globs of `.qmt/knowledge.toml`, the dependency paths of the evidence, `.qmt/**`, and the tool's sources) and run on every push to `dev` and `main`. It blocks: a pull request that changes a selected file and leaves stale evidence fails `CI` (the user's decision of 2026-12-19). Coverage no longer depends on it. The job caches the tool's executable under a key of the sources it is built from, so a pull request that changes none of them (a gpui, documentation or spec change) runs the check without a build.
- **The kernel boundary check and `scripts/count-test-support.py` become their own job** in the agent workflow, so a failure there no longer skips Clippy, the standalone builds and the tests.
- **Checks that ran only by hand run nightly, on the pull-request label `extended` and on manual runs**: `cargo check -p querymt-mobile-ffi`, the root's test without the mesh feature, the wasm32-wasip1 build of `qmt-openai`, type generation (`scripts/generate-types.sh`), and the architecture boundary (`scripts/arch-boundary.py`).
- **Every job of every workflow gets a timeout**, and network-only steps get a step timeout.
- **Cargo runs with `--locked`** in every test workflow, except after `cargo hakari disable`.
- **One coverage upload step** replaces the 19 copies.
- **Fewer network failures**: `[net] retry` and `git-fetch-with-cli` in `.cargo/config.toml`, which every cargo call in every workflow reads; an explicit dependency fetch before `cargo hakari disable`; and `mike` installed from a pinned archive instead of an unpinned git clone.
- **No new build cache, and a cache cleanup that runs.** The repository's cache is full (10.76 GB of 10 GB, read on 2026-12-20), so the new jobs add no `target/` entry. `cache-cleanup.yml` has failed to start on every one of its 61 runs, because GitHub restricts `pull_request_target` on public repositories; it is rewritten with triggers that run, and deletes the caches of closed pull requests and of branch scopes. Pull requests keep their own sccache, so their later pushes stay faster than the first.
- **A consistency check** fails CI when the agent packages, the cargo aliases, the Codecov flags and the data file disagree, when a job has no timeout, or when `actionlint` reports a workflow error.
- New cargo aliases `t-session-core`, `cl-session-core`, `t-recipes`, `cl-recipes`.
- `AGENTS.md`, the OpenSpec project context and the gpui development note describe the new CI.
- **This change acknowledges the knowledge records its own edits make stale** (it edits `.github/workflows/test-gpui.yml` and `crates/querymt-gpui/knowledge/development.md`, which the corpus selects), after its pull request has shown the knowledge job blocking on them.

No Rust source changes. Nothing here is **BREAKING**: no public Rust API, configuration key, hook or middleware behaviour, ACP or provider wire shape, plugin contract, database schema, Python binding or typeshare type changes.

## Non-goals

- **Branch protection.** The user sets it. This change delivers the check to require (`CI`, next to the existing `Regenerate workspace-hack`).
- **The findings of PR #1419.** This change is stacked on #1419 (`chore/clippy_flags`, the user's decision of 2026-12-19). That branch leaves 18 knowledge records stale (8 in `crates/agent-services/knowledge/sessions.md`, 10 in `crates/agent/knowledge/profiles.md`) and puts the kernel one line over its budget. #1419 fixes both; until it does, the knowledge job and the kernel boundary job fail on this change's pull request too.
- **Packages whose tests run in no workflow**, apart from the two added here: `querymt-provider-common` (about 66 tests), `qmt-xai` (about 41), `querymt-mobile-ffi` (about 26; checked, not tested, in the extended set), `qmt-google` (about 17), `querymt-keyring-store` (about 10), `qmt-openrouter` (about 10), `qmt-groq` (4). The consistency check guards the agent packages only.
- **Rebalancing the existing caches.** Which of the `target/` entries are worth their size, and how much each open pull request may hold (1 to 2 GB today), stay as they are. This change adds no such entry and makes the cleanup run.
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

- **Workflows**: new `.github/workflows/ci.yml`, `knowledge.yml`, `extended.yml`, `extended-trigger.yml`; `test-agent.yml`, `lint.yml`, `test-gpui.yml`, `test-qmacp.yml`, `test-querymt.yml`, `test-querymt-remote.yml`, `test-support-crates.yml`, `test-providers.yml`, `test-python-packages.yml`, `nix.yml`, `test-native-abi.yml` become reusable (called by `ci.yml`, still runnable by hand); `cache-cleanup.yml` gets new triggers and a sweep; every other workflow gets timeouts.
- **Scripts**: new `scripts/ci-changes.py`, `scripts/ci-areas.json`, `scripts/test_ci_changes.py`; `scripts/ci-agent-affected.sh` is removed.
- **Configuration**: `.cargo/config.toml` (four aliases, a `[net]` table), `codecov.yml` (two flags), `docs/requirements.txt` (`mike` pinned).
- **Knowledge evidence**: the records of `crates/querymt-gpui/knowledge/development.md` (and any other note) that this change's edits make stale are acknowledged.
- **Documentation**: `AGENTS.md`, `openspec/config.yaml` (project context), `crates/querymt-gpui/knowledge/development.md`, `scripts/README.md`.
- **Cargo packages**: no package's code changes and no feature flag's code changes. Newly tested in CI: `querymt-recipes`, `querymt-agent-session-core`. Newly built in CI on `dev` and `main`: `querymt-mobile-ffi`, `qmt-openai` for wasm32-wasip1, `querymt-agent` with `dashboard-server,oauth` (no `remote`).
- **Contributors**: a pull request that changes a file the knowledge corpus selects must leave no stale record in the tree, so it updates the evidence in the same pull request (the check judges the whole corpus, not only the records its own edits touch). Check names change (`Test Agent / Tests` becomes a job of `CI`), so any saved links or required checks by the old names stop matching. `git-fetch-with-cli` also applies to local builds: cargo fetches git dependencies with the `git` command and its credentials.
- **Runner time**: the knowledge job builds `querymt-agent` only when the sources of the tool changed, and otherwise runs a cached executable (both times measured in the tasks); the extended job set runs on pushes to `dev` and `main`, not on pull requests.
