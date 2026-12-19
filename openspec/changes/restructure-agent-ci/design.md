# Design

## Context

See proposal.md for the motivation. The facts the design builds on, all read on `refact/agent-runtime-ext` at `9132cba84`:

- **12 workflows report on a pull request**, each with its own triggers and concurrency group. `test-agent.yml` and `lint.yml` have no `paths:` filter; `test-gpui.yml`, `test-qmacp.yml`, `test-querymt.yml`, `test-querymt-remote.yml`, `test-support-crates.yml`, `test-providers.yml`, `test-python-packages.yml`, `nix.yml` and `test-native-abi.yml` filter with workflow-level `paths:`.
- **Selection in the agent workflow** is two hand-written layers: the `filters` of the `detect` job in `.github/workflows/test-agent.yml` (23 path groups), and `scripts/ci-agent-affected.sh`, whose `mark` lines repeat the dependency edges of the 19 packages in `PKGS`. Its `sa` lines hold the standalone checks, and `AGENT_FEATURES` repeats the features of the `t-agent` alias of `.cargo/config.toml`.
- **The real graph** is available without a build: `cargo metadata --no-deps --offline --format-version 1` takes 0.09 s here and lists every workspace package with its path dependencies and their kind (normal, dev, build).
- **Drift found against that graph**: `crates/provider-common/**` is under the `kernel` filter, but only `querymt-agent-providers`, `querymt-agent` and `querymt-cli` depend on `querymt-provider-common`. `querymt-agent-session-core` (dev-dependency of the kernel, `querymt-agent-acp` and `querymt-agent-mesh`; dependency of `querymt-gpui`) and `querymt-recipes` (dependency of `querymt-agent-providers` and `querymt-cli`) are in no filter of the agent workflow and in no test command of any workflow. `F_AGENT_READ` marks `config kernel hooks agent`; the readers are `crates/agent-config/src/config/tests.rs`, `crates/agent-middleware/src/config_example_tests.rs` (both read `crates/agent/examples/confs`) and `crates/agent-kernel/src/agent/dispatch_coverage_tests.rs` (reads `crates/agent/src`).
- **The knowledge check** is the step "Check repository knowledge corpus" of the `test` job, after the doctests and before "Create coverage reports". It builds the example `repository_knowledge` of `querymt-agent` (`crates/agent/examples/repository_knowledge.rs`, which uses `querymt_agent::knowledge::host` and so needs the composition root) and runs `check`, which exits 1 on any warning or error. The corpus is defined by `.qmt/knowledge.toml` (`[documents].include`, `[code].include`); each evidence file under `.qmt/knowledge/evidence/` lists the files its records depend on.
- **Timeouts**: `timeout-minutes` appears twice in all workflows (the `clippy` and `test` jobs of `test-agent.yml`).
- **Durations on PR #1400** with every agent package selected: Tests 14 min, Clippy 8 min, Standalone lower 9 min and upper 17 min. `cargo hakari disable` takes about 3 minutes without output in each standalone job.
- **Renovate**: every job skips `renovate[bot]`; `renovate-hakari.yml` regenerates the workspace-hack and pushes, and CI runs on that push.
- **Tools on the runner**: `ubuntu-latest` has Python 3.12 (`tomllib`), cargo and `jq`. Locally Python is 3.9; `/opt/homebrew/bin/python3.15` exists. `scripts/sync_python_package_versions.py` already falls back from `tomllib` to `tomli`.

## Goals / Non-Goals

**Goals:**

- One check (`CI`) whose result is the result of everything that ran for a commit, so it can be required.
- A selection that follows the dependency graph by construction, with one place for what the graph cannot know.
- Each concern reports on its own: tests, lints, standalone builds, repository knowledge, coverage.
- A hung job ends by itself.
- `dev` and `main` run what a pull request runs, plus the checks that are too slow for every pull request.

**Non-Goals:**

- Faster pull-request runs. The wall time of the agent jobs stays about 17 minutes; the change is about structure and coverage of checks.
- A new test layout. The single Tests job and the single Clippy job of the agent packages stay (see proposal.md, Non-goals).
- Changing what any existing test job compiles or which features it uses, apart from `--locked`, the two added packages, and `test-support` of `querymt-agent-protocol-types` (D2).

## Decisions

### D1. One entry workflow that calls reusable workflows, and one gate job

`ci.yml` triggers on `pull_request`, `push` to `dev` and `main`, and `workflow_dispatch`. It has one concurrency group (`ci-<ref>`, cancel-in-progress for pull requests only).

```mermaid
flowchart TD
    E[pull_request / push dev,main / workflow_dispatch] --> C[changes: scripts/ci-changes.py plan]
    C --> L[lint.yml]
    C --> A[test-agent.yml]
    C --> K[knowledge.yml]
    C --> O[gpui, qmacp, querymt, remote, support, providers, python, nix, native-abi]
    C --> X[extended.yml: push and manual runs only]
    L --> G[CI: gate]
    A --> G
    K --> G
    O --> G
    X --> G
    C --> G
```

- Each area is a job of `ci.yml` with `uses: ./.github/workflows/<area>.yml`, `needs: changes`, and an `if:` on the plan's output for that area. A job that is not selected is skipped.
- The area workflows get `on: workflow_call` (with the inputs they need) and keep `workflow_dispatch`. Their `push` and `pull_request` triggers and their `paths:` lists are removed, as are their own `concurrency` blocks.
- The gate is the last job: `name: CI`, `if: always()`, `needs:` every other job. It runs `scripts/ci-changes.py gate` on `toJSON(needs)`: any `failure` or `cancelled` fails it; `success` and `skipped` pass. So it reports on every pull request, whatever was selected.
- `changes` keeps the Renovate rule (`if: github.actor != 'renovate[bot]'`). Then every area is skipped and the gate passes; the blocking check on Renovate's own commit stays `Regenerate workspace-hack`, as `renovate-hakari.yml` documents.
- Secrets pass with `secrets: inherit` (the Codecov token).

Why: a required check must report on every pull request. Workflow-level `paths:` cannot give that (the comment at the top of `test-agent.yml` says so), and twelve independent workflows have no common result.

Alternatives considered:
- *A gate job in each of the twelve workflows, and require all twelve.* Twelve required checks to maintain, twelve copies of path logic, and each workflow would still need a `changes` job of its own.
- *An external "wait for checks" action in one gate workflow.* It polls the API, depends on timing, and adds a third-party action with read access to checks.

### D2. The selection comes from `cargo metadata`; a data file holds the rest

`scripts/ci-changes.py` (Python standard library only; `tomllib`, falling back to `tomli`) has four subcommands:

| Subcommand | Does |
|---|---|
| `plan` | Reads the changed files (one path per line on stdin) and the event, prints the outputs of the `changes` job and a table for the step summary |
| `agent-plan` | From a list of agent packages, prints `test_args`, `features`, `codecov_specs` and the standalone matrix (what `ci-agent-affected.sh` emits today) |
| `check` | The consistency check of D9 |
| `gate` | The gate of D1 |

**Affected packages.** Each changed path belongs to the workspace package whose manifest directory is its longest prefix. For a changed package `C`, let `N(C)` be `C` and every package that reaches `C` through normal or build dependencies. The affected set is `N(C)` plus every package with a dev-dependency on a member of `N(C)`. Dev edges are not followed further: a dev-dependency changes the tests of the package that declares it, not of the packages above it.

**The data file `scripts/ci-areas.json`** holds only what the graph does not:

| Key | Content |
|---|---|
| `shared` | Paths that select everything: `Cargo.toml`, `Cargo.lock`, `.cargo/**`, `.config/**`, `rust-toolchain.toml`, `.github/actions/rust-setup/**`, `.github/workflows/ci.yml`, `scripts/ci-changes.py`, `scripts/ci-areas.json` |
| `reads` | Tests that read another package's files by path: path glob to the packages whose tests read it. Today: `crates/agent/examples/**` to `querymt-agent-config` and `querymt-agent-middleware`; `crates/agent/src/**` to `querymt-agent-kernel`; `docs/docs/agent/**` and `scripts/testdata/**` to the readers task 2.3 finds |
| `areas` | Per area: its packages, extra paths (its own workflow file, scripts it runs), and for the agent area each package's standalone checks and group (`lower` or `upper`) |

Areas and their packages:

| Area | Packages (selected when any is affected) | Extra paths |
|---|---|---|
| `agent` | the 19 of `PKGS`, `querymt-agent-session-core`, `querymt-recipes` | `test-agent.yml`, `scripts/split-codecov.py`, `scripts/check-agent-kernel.py`, `scripts/count-test-support.py`, `scripts/agent-kernel-*.{json,txt}` |
| `gpui` | `querymt-gpui` | `test-gpui.yml`; its `dashboard-embed` job keeps today's five `crates/agent` paths as its own list |
| `qmacp` | `qmacp`, `qmcp` | `test-qmacp.yml` |
| `querymt` | `querymt` | `test-querymt.yml` |
| `remote` | `querymt-remote` | `test-querymt-remote.yml` |
| `support` | `querymt-utils`, `querymt-service-client`, `querymt-cli` | `test-support-crates.yml` |
| `providers` | `qmt-anthropic`, `qmt-codex`, `qmt-kimi-code`, `qmt-ollama`, `qmt-openai`, one matrix entry each | `test-providers.yml` |
| `python` | `querymt-py`, `querymt-agent-py` | `test-python-packages.yml` |
| `nix` | none | `flake.nix`, `flake.lock`, `nix/**`, `nix.yml` (and `shared`) |
| `native-abi` | none | the `paths:` list `test-native-abi.yml` has today (it is narrower than the `querymt` package on purpose) |
| `knowledge` | none | D4 |
| `extended` | `querymt-agent`, `querymt-mobile-ffi`, `qmt-openai` | `extended.yml`, `scripts/generate-types.sh`, `scripts/arch-boundary.py` |

**Features** are read from the `t-<name>` alias of each agent package in `.cargo/config.toml` (`[alias]`), so `AGENT_FEATURES` and the feature strings of `ci-agent-affected.sh` disappear. `querymt-agent-session-core` and `querymt-recipes` get `t-` and `cl-` aliases for that. One feature set differs today: the `t-protocol` alias has `--features test-support`, and the old script passes no feature for `querymt-agent-protocol-types`. CI takes the alias's set, so local and CI builds are the same; task 2.5 lists it as a difference.

**Changed files** come from git, not from the pull-request API (which lists at most 3000 files; PR #1400 has more). On a pull request `HEAD` is the merge commit and its first parent is the base, which `.github/actions/rust-setup/action.yml` ("Read-only sccache for pull requests that change Cargo.lock") already relies on: fetch that parent with depth 1 and run `git diff --name-only --no-renames <base> HEAD`. On a push the base is `github.event.before`. If the base cannot be fetched, or on `workflow_dispatch`, everything is selected.

**Events:**

| | `pull_request` | `push` to `dev`, `main` | `workflow_dispatch` |
|---|---|---|---|
| Selection | affected packages | affected packages; the agent area widens to all its packages when any is selected (as today, which keeps every coverage flag fresh) | everything |
| `knowledge` | when its inputs changed (D4) | always | always |
| `extended` | never | when selected | always |

The `changes` job calls cargo with `RUSTUP_TOOLCHAIN=stable`, so rustup does not install the targets `rust-toolchain.toml` lists just to read manifests.

Why: the edges were already wrong in three places within weeks of the split, and every new package means edits in both layers. `cargo metadata` is the same graph Cargo builds from.

Alternatives considered:
- *Keep the bash script and add a check that compares its edges with `cargo metadata`.* Two things to maintain, and the comparison is as much code as the derivation.
- *`dorny/paths-filter` with one generated filter per package.* Still a generated copy of the graph, and the API file limit stays.

### D3. The agent workflow: same jobs, driven by a package list

`test-agent.yml` takes one input, `packages` (a JSON array of package names; empty means all). Its first job runs `ci-changes.py agent-plan`, the kernel boundary check (`scripts/check-agent-kernel.py`, as today) and `scripts/count-test-support.py`. `clippy`, `standalone` and `test` keep their commands, with these changes:

- The step "Check repository knowledge corpus" leaves the `test` job (D4), so "Create coverage reports" and the upload always follow the doctests.
- The 19 "Upload coverage (<package>)" steps become one step that loops over the files `scripts/split-codecov.py` wrote and uploads each with its flag through the Codecov CLI (`codecovcli upload-process --disable-search -f <file> -F <flag>`, pinned version, a failed upload is a warning as `fail_ci_if_error: false` is today). `codecov.yml` gets the flags `agent-session-core` and `recipes`.
- The three "dependency exclusions" steps test membership in the package list (`contains(fromJSON(...), 'querymt-agent-core')`) instead of per-package outputs.
- `standalone` gets a `cargo fetch --locked` step before "Disable workspace-hack", so network time shows as its own step, and both get step timeouts (D6). `cargo hakari disable` cannot take `--locked`; the checks after it change the lock by design.
- Every other cargo call gets `--locked` (D7).

`querymt-agent-session-core` goes into the `lower` standalone group, `querymt-recipes` too (its checks are decided in task 2.2 from its declared features).

Alternative considered for the upload: one matrix job per flag (a runner start per package and an artifact hand-over), or one upload carrying every flag (it relies on Codecov filtering each flag by its `paths`, which could not be verified here).

### D4. Repository knowledge is a job of its own, and it blocks

`knowledge.yml` builds `cargo build --locked -p querymt-agent --example repository_knowledge` with the features of the `t-agent` alias and runs `<exe> --root . check`. Exit 1 fails the job, and through the gate the pull request (the user's decision of 2026-12-19).

It is selected on a pull request when a changed file is one of:
- a file matching `[documents].include` or `[code].include` of `.qmt/knowledge.toml`, read from that file;
- a dependency path named in any `.qmt/knowledge/evidence/**/*.json` (the files whose change makes a record stale);
- under `.qmt/`;
- the tool: `crates/agent-knowledge/**`, `crates/agent/examples/repository_knowledge.rs`, `knowledge.yml`.

It always runs on pushes to `dev` and `main` and on manual runs, so the state of `dev` is known after every merge.

The tests compiled into the example (its exit-code and headless contracts) stay in the agent `test` job (`--example repository_knowledge` in the nextest call). A change to the corpus no longer selects `querymt-agent` (`F_CORPUS` did, only to reach the check).

Cost: a separate, uninstrumented build of `querymt-agent`. It shares no compiler output with the instrumented `test` job. Its own rust-cache key holds the third-party `target/`, and sccache serves unchanged workspace crates. Task 4.2 records the measured time.

Alternatives considered:
- *Keep the step in `test` with `continue-on-error` and a small follow-up job that reports its outcome.* No second build, but the check would run only when the agent tests run, which is the trigger gap this change closes.
- *Move the tool into `querymt-agent-knowledge`.* It needs `querymt_agent::knowledge::host`; that is a code change outside this change (proposal.md, Non-goals).
- *Report on pull requests, block on `dev` only.* Rejected by the user.

### D5. The extended set runs on `dev`, `main` and manual runs

`extended.yml` has three jobs:

| Job | Steps |
|---|---|
| `builds` | `cargo check --locked -p querymt-mobile-ffi`; `cargo nextest run --locked --profile ci -p querymt-agent --lib --tests --features dashboard-server,oauth -E 'test(/mesh_section_in_a_build_without_the_mesh_feature/)'` |
| `wasm-types` | `cargo build --locked -p qmt-openai --release --target wasm32-wasip1`; install `typeshare-cli` 1.13.4; `scripts/generate-types.sh`, then assert `target/generated/types.ts` is not empty |
| `boundary` | `rust-analyzer scip` for the crates and the `scripts/arch-boundary.py` call of `openspec/changes/merge-runtime-split-into-dev/records/stage-3.md` ("Boundary check"), with its `--expect-zero` list |

These are the commands of tasks 8.2 and 8.3 of `merge-runtime-split-into-dev` that no workflow runs. `cargo check -p querymt-agent --no-default-features` and the kernel doctest are already covered (`standalone` and "Run doctests"), and `querymt-agent-py` by `test-python-packages.yml`.

Why not on pull requests: `builds` compiles the root twice more with other feature sets, and `boundary` indexes about twenty crates. Before PR #1400 lands, a manual run of `ci.yml` on the branch shows the whole set.

`querymt-mobile-ffi` is checked without `-D warnings`: it has 23 warnings of its own today, and fixing them is not part of this change. `AGENTS.md` stops saying it is not built in CI.

### D6. Timeouts everywhere

Every job that has steps gets `timeout-minutes`. The value is three times the longest of the job's last ten successful runs, rounded up to a multiple of 5, at least 10. New jobs start at: `changes` 10, gate 5, `knowledge` 30, `builds` 60, `wasm-types` 30, `boundary` 60, and are corrected by the same rule after their first runs (task 8.3). Jobs that call a reusable workflow cannot carry a timeout; the jobs inside do.

Steps that only use the network get `timeout-minutes: 5`: `cargo fetch`, `cargo hakari disable`, tool installs, `pip install`. This covers all 27 workflows, including publish, release, nightly and build.

`ci-changes.py check` scans the job blocks of every workflow file and fails when one has neither `timeout-minutes` nor `uses`.

### D7. `--locked`

Every `cargo build`, `check`, `clippy`, `test`, `nextest` and `llvm-cov` call in the workflows `ci.yml` calls gets `--locked`. The exception is everything after `cargo hakari disable` in the standalone jobs of `test-agent.yml` and `test-querymt-remote.yml`, which removes the workspace-hack's dependencies from the lock.

### D8. Network failures

- `.github/actions/rust-setup/action.yml` exports `CARGO_NET_RETRY=10` and `CARGO_NET_GIT_FETCH_WITH_CLI=true`.
- `docs/requirements.txt` installs `mike` from the archive of one commit (`mike @ https://github.com/squidfunk/mike/archive/<sha>.zip`) instead of `git+https://github.com/squidfunk/mike.git`. pip downloads an archive with its own retries, and the version is fixed. The commit is the head of `squidfunk/mike` when task 7.2 runs, recorded there.

### D9. A consistency check instead of "keep in sync" comments

`ci-changes.py check` runs in the `changes` job and fails when:

- a workspace package named `querymt-agent` or `querymt-agent-*` (the Python binding excepted) is missing from the agent area, or the area names a package that is not in the workspace;
- an agent-area package has no `t-<name>` or `cl-<name>` alias, or the two aliases disagree on package or features;
- an agent-area package has no flag in `codecov.yml`, or the flag's path is not the package's directory;
- a `reads` or extra path matches no file;
- a job has no timeout (D6).

`scripts/test_ci_changes.py` (`unittest`) also runs there: the affected-set rule on a small fixed graph (normal, dev and build edges; the dev edge not followed), the events table of D2, glob matching, the gate, and invariants on the real graph (a kernel change selects every feature package and the root; a root-only change selects only the root in the agent area; a `querymt-recipes` change selects `querymt-agent-providers`, `querymt-agent-mesh` and `querymt-agent`).

### D10. Order with the other two changes

This change is applied on `refact/agent-runtime-ext`, because `dev` still has `querymt-agent-runtime` and the old script. Then, outside this change: the knowledge evidence is acknowledged (the workflow follow-up of `split-runtime-into-kernel-and-extensions`; it must follow, since this change edits `.github/workflows/test-gpui.yml`, which the corpus selects), `dev` is merged once more, and PR #1400 lands when `CI` is green (task 8.7 of `merge-runtime-split-into-dev`).

## Risks / Trade-offs

- [A selection bug skips a job that should run, and the gate counts `skipped` as passing] → The rule is unit-tested; `shared` paths select everything; a push to `dev` widens the agent area to all its packages; the plan table is in the step summary of every run; `workflow_dispatch` selects everything.
- [The `changes` job fails, for example because cargo cannot read a manifest] → The gate fails with it, so nothing merges unchecked; the cause is in one small job.
- [Check names change, so existing protections or bookmarks by the old names stop matching] → Stated in proposal.md; the user sets protection after this change.
- [The knowledge job adds a build of `querymt-agent` to pull requests that touch corpus files] → Its own cache key and sccache; time recorded in task 4.2; moving the tool is the named follow-up.
- [Contributors meet a failing knowledge job for files they did not know were selected] → The job's failure text names the command to run (`repository_knowledge acknowledge`), and `AGENTS.md` describes the rule.
- [A timeout from the three-times rule is too tight on a cold cache] → The minimum is 10 minutes, the rule uses the longest of ten runs, and task 8.3 corrects values after the first runs.
- [The glob matching of `ci-changes.py` differs from the knowledge crate's] → `*` stops at `/` and `**` does not; evidence dependency paths are matched exactly and cover the files that matter; a wider match only costs a run.
- [The Codecov CLI behaves differently from the action] → The first run's upload log and the flags Codecov shows for the commit are compared with the last run of the old steps (task 3.3).
- [Nested reusable workflows hide a skipped area in the checks list] → The plan table says which areas were selected and why.

## Migration Plan

1. Script, data file, tests and aliases land first; nothing calls them yet (group 2).
2. The area workflows get `workflow_call` next to their old triggers, with timeouts and `--locked` (groups 3 to 5, 7). CI still runs the old way.
3. `ci.yml` is added and the old `push` and `pull_request` triggers are removed in one commit, so no push runs both (group 6).
4. Verification on PR #1400: a pull-request run, and a manual run of `ci.yml` (group 8).

Rollback is reverting the commit of step 3: the area workflows still have their jobs, and their old triggers come back with it. `scripts/ci-agent-affected.sh` is deleted in step 3, in the same commit, for the same reason.

## Open Questions

- The Codecov CLI version to pin: the current release when task 3.3 runs.
