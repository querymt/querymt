# Design

## Context

See proposal.md for the motivation. The facts the design builds on were read on `refact/agent-runtime-ext` at `9132cba84` and re-checked on `chore/clippy_flags` at `8f9b443da` (PR #1419), where this change applies: since `9132cba84` nothing under `.github/`, `.cargo/`, `scripts/ci-agent-affected.sh`, `codecov.yml` or `docs/requirements.txt` changed, and `.qmt/knowledge.toml` gained three code globs.

- **PR #1400 landed** on 2026-12-19 at 06:33 UTC. The first push run on `dev` (50454997019) failed only in "Check repository knowledge corpus"; `07f499b47` acknowledged the evidence, and Test Agent on `dev` has been green since.
- **On `8f9b443da`** `repository_knowledge --root . check` exits 1 with 18 `evidence_changed` warnings (8 in `crates/agent-services/knowledge/sessions.md`, 10 in `crates/agent/knowledge/profiles.md`), caused by #1419's edits. #1419's `Detect affected packages` job fails in `scripts/check-agent-kernel.py` (49644 kernel production lines against a budget of 49643, run 50512915414), so Clippy, both Standalone jobs and Tests are skipped and the knowledge check never runs.
- **11 workflows run the pull-request checks of the code.** `test-agent.yml` and `lint.yml` have no `paths:` filter; `test-gpui.yml`, `test-qmacp.yml`, `test-querymt.yml`, `test-querymt-remote.yml`, `test-support-crates.yml`, `test-providers.yml`, `test-python-packages.yml`, `nix.yml` and `test-native-abi.yml` filter with workflow-level `paths:`. Each has its own triggers and concurrency group.
- **Selection in the agent workflow** is two hand-written layers: the `filters` of the `detect` job in `.github/workflows/test-agent.yml` (23 path groups), and `scripts/ci-agent-affected.sh`, whose `mark` lines repeat the dependency edges of the 19 packages in `PKGS`. Its `sa` lines hold the standalone checks, and `AGENT_FEATURES` repeats the features of the `t-agent` alias of `.cargo/config.toml`.
- **The real graph** is available without a build: `cargo metadata --no-deps --offline --format-version 1` takes under 0.1 s here and lists every workspace package with its path dependencies and their kind (normal, dev, build).
- **Drift found against that graph**: `crates/provider-common/**` is under the `kernel` filter, but only `querymt-agent-providers`, `querymt-agent`, `querymt-cli`, `querymt-recipes`, `qmt-llama-cpp` and `qmt-mrs` depend on `querymt-provider-common`. `querymt-agent-session-core` (dev-dependency of the kernel, `querymt-agent-acp` and `querymt-agent-mesh`; dependency of `querymt-gpui`) and `querymt-recipes` (dependency of `querymt-agent-providers` and `querymt-cli`) are in no filter of the agent workflow and in no test command of any workflow. `F_AGENT_READ` marks `config kernel hooks agent`; the readers are `crates/agent-config/src/config/tests.rs`, `crates/agent-middleware/src/config_example_tests.rs` (both read `crates/agent/examples/confs`) and `crates/agent-kernel/src/agent/dispatch_coverage_tests.rs` (reads `crates/agent/src`).
- **Reads outside the package's directory** that no Cargo edge covers, from a scan of `include_str!`, `include_bytes!`, `#[path]` and `CARGO_MANIFEST_DIR` joins on `8f9b443da`: `querymt-recipes` embeds `recipes/catalog.json` in product code (`crates/recipes/src/catalog.rs:25`) and its tests read `recipes/` and `docs/docs/core/recipes.md`; the kernel's `dispatch_coverage_tests.rs` reads `crates/agent-delegation/src` (above the kernel); `querymt-agent-config` and `querymt-gpui` read `demos/clips`; `querymt-gpui` reads `.github/workflows/build.yml` (`src/main.rs:752`) and compiles `crates/querymt-utils/build_support/version.rs` through `#[path]` in `build.rs` without depending on `querymt-utils`; `qmacp` embeds `skills/qmacp/*.md`; `querymt` reads `providers.example.toml`; the agent config, delegation and middleware tests read `docs/docs/agent/*.md`; `querymt-agent-services` reads `scripts/testdata`.
- **The knowledge check** is the step "Check repository knowledge corpus" of the `test` job, after the doctests and before "Create coverage reports". It builds the example `repository_knowledge` of `querymt-agent` (`crates/agent/examples/repository_knowledge.rs`, which uses `querymt_agent::knowledge::host` and so needs the composition root) and runs `check`, which exits 1 on any warning or error. It judges the whole corpus. The corpus is defined by `.qmt/knowledge.toml` (`[documents].include`, `[code].include`); each evidence file under `.qmt/knowledge/evidence/` lists, per record, the files the record depends on with a hash of each whole file.
- **Timeouts**: `timeout-minutes` appears twice in all workflows (the `clippy` and `test` jobs of `test-agent.yml`).
- **Durations on PR #1400** with every agent package selected: Tests 14 min, Clippy 8 min, Standalone lower 9 min and upper 17 min. `cargo hakari disable` takes about 3 minutes without output in each standalone job.
- **Rust setup**: the workflows that use `.github/actions/rust-setup` get its environment; `test-providers.yml`, `lint.yml`, `nix.yml` and `renovate-hakari.yml` install Rust directly. Environment set by a caller does not reach a reusable workflow.
- **Caches** (read on 2026-12-20): the repository's limit is 10 GB with 7 days of retention, and 10.76 GB are in use. Two rust-cache entries exist in the whole repository, both on `dev`: `gpui-dashboard-embed` (2.93 GB) and `agent-test` (2.51 GB); the other twelve shared keys have no entry. sccache holds 9 entries on `dev` and about 5.5 GB in about 8,300 entries in the scopes of four open pull requests. A pull request reads its own scope, its base branch and `dev`, and writes only its own. rust-cache entries are saved only by pushes to `dev`; sccache is read-write on pull requests (read-only when the pull request changes `Cargo.lock`), so a later push of a pull request reuses what its first push compiled. Every rust-cache use sets `shared-key`, so no key holds a job id; the key does hold a hash of `.cargo/config.toml`, `rust-toolchain.toml`, `Cargo.lock` and every member's `Cargo.toml`.
- **`cache-cleanup.yml` has never run.** All 61 runs since it was added (2026-12-04) are `startup_failure`: "GitHub restricts `pull_request_target` on public repositories by default. To allow the event trigger, configure an Actions policy." The caches of closed pull requests leave only by eviction.
- **Manual starts**: GitHub starts a workflow by hand only if its file is on the default branch or the workflow has run at least once. `ci.yml`, `knowledge.yml`, `extended.yml` and `extended-trigger.yml` are new. `knowledge.yml` and `extended.yml` only ever run as called workflows, so before this change is on `dev` they run only through `ci.yml` and `extended-trigger.yml`. A schedule runs only from the default branch, so the nightly run starts once this change is on `dev`.
- **Renovate**: every job skips `renovate[bot]`; `renovate-hakari.yml` regenerates the workspace-hack and pushes, and CI runs on that push.
- **Tools on the runner**: `ubuntu-latest` has Python 3.12 (`tomllib`, no guaranteed PyYAML), cargo and `jq`. Locally Python is 3.9; `/opt/homebrew/bin/python3.15` exists. `scripts/sync_python_package_versions.py` already falls back from `tomllib` to `tomli`.

## Goals / Non-Goals

**Goals:**

- One check (`CI`) whose result is the result of everything that ran for a commit, so it can be required.
- A selection that follows the dependency graph by construction, with one place for what the graph cannot know, and a test that keeps that place complete.
- Each concern reports on its own: tests, lints, standalone builds, the kernel boundary, repository knowledge, coverage.
- A hung job ends by itself.
- `dev` and `main` run what a pull request runs, plus the checks that are too slow for every pull request, for every push.

**Non-Goals:**

- Faster pull-request runs. The wall time of the agent jobs stays about 17 minutes; the change is about structure and coverage of checks.
- A new test layout. The single Tests job and the single Clippy job of the agent packages stay (see proposal.md, Non-goals).
- Changing what any existing test job compiles or which features it uses, apart from `--locked`, the two added packages, and `test-support` of `querymt-agent-protocol-types` (D2).

## Decisions

### D1. One entry workflow that calls reusable workflows, and one gate job

`ci.yml` triggers on `pull_request`, `push` to `dev` and `main`, and `workflow_dispatch`.

```mermaid
flowchart TD
    E[pull_request / push dev,main / workflow_dispatch] --> C[changes: scripts/ci-changes.py check, plan]
    C --> L[lint.yml]
    C --> A[test-agent.yml]
    C --> K[knowledge.yml]
    C --> O[gpui, qmacp, querymt, remote, support, providers, python, nix, native-abi]
    L --> G[CI: gate]
    A --> G
    K --> G
    O --> G
    C --> G
```

- Each area is a job of `ci.yml` with `uses: ./.github/workflows/<area>.yml`, `needs: changes`, and an `if:` on the plan's output for that area. A job that is not selected is skipped.
- The area workflows get `on: workflow_call` (with the inputs they need) and keep `workflow_dispatch`. Their `push` and `pull_request` triggers and their `paths:` lists are removed, as are their own `concurrency` blocks.
- The gate is the last job: `name: CI`, `if: always()`, `needs:` every other job. It runs `scripts/ci-changes.py gate` on `toJSON(needs)`: any `failure` or `cancelled` fails it; `success` and `skipped` pass. So it reports on every pull request, whatever was selected.
- **Concurrency**: pull requests use the group `ci-<ref>` with cancel-in-progress, so a newer push supersedes the run in progress. Pushes to `dev` and `main` use `ci-<ref>-<sha>`: GitHub keeps one pending run per group and drops the older pending one, and the selection of a push is the diff of that push alone, so a shared group would leave a merged commit untested when three merges arrive during one run.
- **Permissions**: a called workflow cannot hold more than its calling job grants. `ci.yml` sets `contents: read` at the top and grants each calling job what the jobs of its workflow use (task 7.1 lists them). The changed files come from git (D2), so `pull-requests: read` is no longer needed.
- `changes` keeps the Renovate rule (`if: github.actor != 'renovate[bot]'`). Then every area is skipped and the gate passes; the blocking check on Renovate's own commit stays `Regenerate workspace-hack`, as `renovate-hakari.yml` documents.
- Secrets pass with `secrets: inherit` (the Codecov token).

Why: a required check must report on every pull request. Workflow-level `paths:` cannot give that (the comment at the top of `test-agent.yml` says so), and eleven independent workflows have no common result.

Alternatives considered:
- *A gate job in each of the eleven workflows, and require all eleven.* Eleven required checks to maintain, eleven copies of path logic, and each workflow would still need a `changes` job of its own.
- *An external "wait for checks" action in one gate workflow.* It polls the API, depends on timing, and adds a third-party action with read access to checks.

### D2. The selection comes from `cargo metadata`; a data file holds the rest

`scripts/ci-changes.py` has five subcommands. `plan`, `agent-plan`, `knowledge-key` and `gate` use the Python standard library only (`tomllib`, falling back to `tomli`); `check` also reads YAML (the job blocks of the workflows, `codecov.yml`) with PyYAML 6.0.3, which the `changes` job installs at that version.

| Subcommand | Does |
|---|---|
| `plan` | Reads the changed files (one path per line on stdin) and the event, prints the outputs of the `changes` job and a table for the step summary |
| `agent-plan` | From a list of agent packages, prints the resolved package list, `test_args`, `features`, `codecov_specs` and the standalone matrix (what `ci-agent-affected.sh` emits today) |
| `knowledge-key` | Prints the cache key of the knowledge tool's executable (D4) |
| `check` | The consistency check of D9 |
| `gate` | The gate of D1 |

**Affected packages.** Each changed path belongs to the workspace package whose manifest directory is its longest prefix. For a changed package `C`, let `N(C)` be `C` and every package that reaches `C` through normal or build dependencies. The affected set is `N(C)` plus every package with a dev-dependency on a member of `N(C)`. Dev edges are not followed further: a dev-dependency changes the tests of the package that declares it, not of the packages above it. A path listed under `reads` (below) counts as a change of each package that reads it.

**The data file `scripts/ci-areas.json`** holds only what the graph does not:

| Key | Content |
|---|---|
| `shared` | Paths that select everything: `Cargo.toml`, `Cargo.lock`, `.cargo/**`, `.config/**`, `rust-toolchain.toml`, `.github/actions/rust-setup/**`, `.github/workflows/ci.yml`, `scripts/ci-changes.py`, `scripts/ci-areas.json` |
| `reads` | Files a package reads outside its own directory: path glob to the packages that read it |
| `areas` | Per area: its packages, extra paths (its own workflow file, scripts it runs), and for the agent area each package's standalone checks and group (`lower` or `upper`) |

**When a read needs a `reads` entry.** A read is any `include_str!`, `include_bytes!`, `#[path]` or `CARGO_MANIFEST_DIR` join in a package's sources, tests, examples or build script that resolves outside the package's directory. It needs an entry when the reader is in an area or is a dependency of a package in an area (the key of D4 hashes the entries of those too), and the target is not inside a package the reader already depends on (normal, build or dev), since a change there selects the reader anyway. On `8f9b443da`:

| Path | Read by |
|---|---|
| `crates/agent/examples/**` | `querymt-agent-config`, `querymt-agent-middleware` |
| `crates/agent/src/**`, `crates/agent-delegation/src/**` | `querymt-agent-kernel` |
| `docs/docs/agent/**` | `querymt-agent-config`, `querymt-agent-delegation`, `querymt-agent-middleware` |
| `scripts/testdata/**` | `querymt-agent-services` |
| `recipes/**`, `docs/docs/core/recipes.md` | `querymt-recipes` |
| `demos/clips/**` | `querymt-agent-config`, `querymt-gpui` |
| `.github/workflows/build.yml`, `crates/querymt-utils/build_support/**` | `querymt-gpui` |
| `skills/qmacp/**` | `qmacp` |
| `providers.example.toml` | `querymt` |

Task 2.3 completes the table from a scan of the whole tree, and a unit test (D9) repeats that scan and fails when a read that needs an entry has none.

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

**Features** are read from the `t-` alias in `[alias]` of `.cargo/config.toml` whose `-p` argument names the package (the alias names are short forms: `t-protocol` is `querymt-agent-protocol-types`), so `AGENT_FEATURES` and the feature strings of `ci-agent-affected.sh` disappear. `querymt-agent-session-core` and `querymt-recipes` get `t-` and `cl-` aliases for that. One feature set differs today: the `t-protocol` alias has `--features test-support`, and the old script passes no feature for `querymt-agent-protocol-types`. CI takes the alias's set, so local and CI builds are the same; task 2.5 lists it as a difference.

**Narrower than today, by the graph.** The hand-written filters select more than the graph in places; the new selection drops these on purpose, and tasks 2.5 and 2.6 confirm each:
- `crates/provider-common/**` no longer selects the kernel and the packages above it, `querymt` or `querymt-remote`.
- `crates/providers/openai/**` (in `shared` today) selects the packages that depend on `qmt-openai`, including through dev edges (`querymt-agent-core`, `querymt-agent-services`, `querymt-remote`), not every agent package.
- `crates/workspace-hack/**` (in `shared` today) no longer selects `querymt-agent-protocol-types`, which does not depend on it.
- A `querymt-agent-sqlite` change no longer selects `querymt-agent-config`; a corpus change no longer selects `querymt-agent` (D4).
- A note under `<package>/knowledge/` is not a change to the package: nothing compiles or tests it with the package (no `include_str!` of a note exists), so it selects the `knowledge` area (D4) and no package. Over the last 40 pushes to `dev` (records/selection-diff.md) this and the missing push widening drop the agent packages run from 504 to 465.

Not done, a follow-up (the user's decision of 2026-12-20): `Cargo.lock` still counts as `shared` and selects everything. Diffing the lock against the base to find the packages whose version or dependencies changed would narrow that; 14 of the 20 pushes that still select all 21 packages do so for `Cargo.lock`.

**Changed files** come from git, not from the pull-request API (which lists at most 3000 files; PR #1400 had more). On a pull request `HEAD` is the merge commit and its first parent is the base, which `.github/actions/rust-setup/action.yml` ("Read-only sccache for pull requests that change Cargo.lock") already relies on: fetch that parent with depth 1 and run `git diff --name-only --no-renames <base> HEAD`. On a push the base is `github.event.before`. If the base cannot be fetched, or on `workflow_dispatch`, everything is selected.

**Events:**

| | `pull_request` | `push` to `dev`, `main` | `workflow_dispatch` |
|---|---|---|---|
| Selection | affected packages | affected packages, as on a pull request (the user's decision of 2026-12-20: no widening; `carryforward` in `codecov.yml` keeps the coverage of the packages a push leaves out) | everything |
| `knowledge` | when its inputs changed (D4) | always | always |

The `changes` job calls cargo with `RUSTUP_TOOLCHAIN=stable`, so rustup does not install the targets `rust-toolchain.toml` lists just to read manifests.

Why: the edges were already wrong in three places within weeks of the split, and every new package means edits in both layers. `cargo metadata` is the same graph Cargo builds from.

Alternatives considered:
- *Keep the bash script and add a check that compares its edges with `cargo metadata`.* Two things to maintain, and the comparison is as much code as the derivation.
- *`dorny/paths-filter` with one generated filter per package.* Still a generated copy of the graph, and the API file limit stays.

### D3. The agent workflow: same jobs, driven by a package list

`test-agent.yml` takes one input, `packages` (a JSON array of package names; empty means all). Its first job, `plan`, runs `ci-changes.py agent-plan` and outputs the **resolved** list, which is never empty when the workflow runs. Every condition in the workflow (the three "dependency exclusions" steps, `--example repository_knowledge` in the nextest call, the upload) tests membership in that output (`contains(fromJSON(needs.plan.outputs.packages), 'querymt-agent-core')`), never the input: with the input `[]` the exclusion steps would silently skip.

A second job, `boundary` ("Kernel boundary"), runs `scripts/check-agent-kernel.py` and `scripts/count-test-support.py`. It has no `needs` and nothing needs it: it needs no build, and its failure reports on its own instead of skipping Clippy, the standalone builds and the tests, as the `detect` step does today (run 50512915414 of #1419).

`clippy`, `standalone` and `test` keep their commands, with these changes:

- The step "Check repository knowledge corpus" leaves the `test` job (D4), so "Create coverage reports" and the upload always follow the doctests.
- The 19 "Upload coverage (<package>)" steps become one step that loops over the files `scripts/split-codecov.py` wrote and uploads each with its flag through the Codecov CLI (`codecovcli upload-process --disable-search -f <file> -F <flag>`). The CLI is downloaded at a pinned version and its SHA-256 is checked before it runs; a failed upload is a warning, as `fail_ci_if_error: false` is today. `codecov.yml` gets the flags `agent-session-core` and `recipes`.
- `standalone` gets a `cargo fetch --locked` step before "Disable workspace-hack", so network time shows as its own step. Both steps get timeouts by the rule of D6 from their measured durations (`cargo hakari disable` takes about 3 minutes, so a 5-minute cap would be too tight). `cargo hakari disable` cannot take `--locked`; the checks after it change the lock by design.
- Every other cargo call gets `--locked` (D7).

`querymt-agent-session-core` goes into the `lower` standalone group, `querymt-recipes` too (its checks are decided in task 2.2 from its declared features).

Alternative considered for the upload: one matrix job per flag (a runner start per package and an artifact hand-over), or one upload carrying every flag (it relies on Codecov filtering each flag by its `paths`, which could not be verified here).

### D4. Repository knowledge is a job of its own, and it blocks

`knowledge.yml` runs `<exe> --root . check`, where `<exe>` is the example `repository_knowledge` of `querymt-agent` with the features of the `t-agent` alias: restored from a cache when the sources it is built from are unchanged, built otherwise (below). Exit 1 fails the job, and through the gate the pull request (the user's decision of 2026-12-19). On failure the job prints, for each finding, the `repository_knowledge acknowledge` command that clears it once the record has been reviewed.

It is selected on a pull request when a changed file is one of:
- a file matching `[documents].include` or `[code].include` of `.qmt/knowledge.toml`, read from that file;
- a dependency path named in any `.qmt/knowledge/evidence/**/*.json` (the files whose change makes a record stale);
- under `.qmt/`;
- the tool: `crates/agent-knowledge/**`, `crates/agent/examples/repository_knowledge.rs`, `knowledge.yml`.

It always runs on pushes to `dev` and `main` and on manual runs, so the state of `dev` is known after every merge.

`check` judges the whole corpus, so a selected pull request fails for any stale record in its tree, including records its base made stale. The selection decides only whether the check runs; the per-record view is the tool's (a follow-up, with the move of the tool).

The tests compiled into the example (its exit-code and headless contracts) stay in the agent `test` job (`--example repository_knowledge` in the nextest call). A change to the corpus no longer selects `querymt-agent` (`F_CORPUS` did, only to reach the check).

**The executable is cached, not the build.** A build of the tool is a separate, uninstrumented build of `querymt-agent` that shares no compiler output with the instrumented `test` job. A `target/` entry for it would be about the size of `agent-test` (2.5 GB), which the quota cannot hold, and `dev`'s sccache entries do not survive there either (Context). What `check` reports depends only on the sources the tool is built from, so the job caches the executable:

- `ci-changes.py knowledge-key` prints `knowledge-bin-v1-<image>-<arch>-<hash>`. The hash is over the output of `git ls-tree -r HEAD` (mode, blob id and path; no file is read) for: the directories of `querymt-agent` and of every workspace package it reaches through normal and build dependencies and its own dev-dependencies (26 packages on `8f9b443da`; `querymt-gpui`, `querymt-agent-session-core`, the `qmt-*` providers, `qmacp` and the Python bindings are not among them); the `reads` paths of those packages (D2; `recipes/catalog.json` is compiled into `querymt-recipes`); `Cargo.toml`, `Cargo.lock`, `.cargo/config.toml` (which holds the feature list) and `rust-toolchain.toml`; and `knowledge.yml` (which holds the build command). `<image>` and `<arch>` are the runner's `ImageOS` and `RUNNER_ARCH`, because the executable links system libraries. The compiler version is not in the key: `rust-toolchain.toml` names `stable`, and a newer compiler does not change what `check` reports.
- The job restores that key with `actions/cache/restore`, exact match only. There are no `restore-keys`: an executable of other sources would report with another tool.
- **Hit**: the job runs `check` with the restored executable. It sets up no Rust toolchain and compiles nothing.
- **Miss**: the job sets Rust up with the registry-only key (`cache-key: small-crates`, `cache-targets: "false"`) and sccache, builds with `cargo build --locked -p querymt-agent --example repository_knowledge` and the alias's features, runs `check`, and saves the executable without its debug sections (`strip --strip-debug`) under the key, whatever `check` returned. It saves on pushes to `dev` and `main` and on pull requests; a manual run on another ref only restores.

So a pull request that changes none of those sources (a gpui, documentation or spec change, the common trigger of this job) takes the executable `dev` saved, and a later push of an agent pull request that changes only notes or evidence takes the one its own earlier push saved. A pull request that changes the sources builds once per push that does. Each merge that changes them leaves one more entry on `dev`; the sweep of D11 keeps the three newest. Task 4.3 records the size of the entry and the time of a miss and of a hit.

Alternatives considered:
- *A rust-cache `target/` entry for the job.* About 2.5 GB more in a 10 GB quota that today holds two such entries.
- *Restore the `gpui-dashboard-embed` entry without saving.* It ties the job to another job's key and feature set, and restores 2.9 GB on every miss.
- *Keep the step in `test` with `continue-on-error` and a small follow-up job that reports its outcome.* No second build, but the check would run only when the agent tests run, which is the trigger gap this change closes.
- *Move the tool into `querymt-agent-knowledge`.* It needs `querymt_agent::knowledge::host`; that is a code change outside this change (proposal.md, Non-goals).
- *Report on pull requests, block on `dev` only.* Rejected by the user.

### D5. The extended set runs nightly, on a pull-request label and by hand

`extended-trigger.yml` decides whether the set runs and calls `extended.yml`. It is not part of `ci.yml`, so the plan has no `extended` area and `CI` does not wait for it.

| Trigger | Runs when |
|---|---|
| `schedule` (02:30 UTC daily, from `dev`) | the head of `dev` differs from the head of the last successful scheduled run (`gh run list --workflow extended-trigger.yml --event schedule --status success --branch dev`); a night with no new commit costs a few seconds |
| `pull_request` (`labeled`, `synchronize`, `reopened`) | the pull request has the label `extended`; the run repeats on every push while the label stays, and a push to a pull request without the label starts the workflow and skips its jobs |
| `workflow_dispatch` | always |

Pushes to `dev` and `main` do not run it. The first version of this design ran it on every push that reached `querymt-agent`, `querymt-mobile-ffi` or `qmt-openai` or a `shared` file; replayed over the last 40 pushes to `dev`, that was 24 of them (every Renovate bump of `Cargo.lock`, and almost every agent change, because `querymt-agent` is at the top of the graph), and one run costs about 20 minutes of runner time. Nightly bounds the cost to one run a day whatever is merged.

`extended.yml` has three jobs:

| Job | Steps |
|---|---|
| `builds` | `cargo check --locked -p querymt-mobile-ffi`; `cargo nextest run --locked --profile ci -p querymt-agent --lib --tests --features dashboard-server,oauth -E 'test(/mesh_section_in_a_build_without_the_mesh_feature/)'` |
| `wasm-types` | `cargo build --locked -p qmt-openai --release --target wasm32-wasip1`; install `typeshare-cli` 1.13.4; `scripts/generate-types.sh`, then assert `target/generated/types.ts` is not empty |
| `boundary` | `rust-analyzer scip` for the crates and the `scripts/arch-boundary.py` call of `openspec/changes/merge-runtime-split-into-dev/records/stage-3.md` ("Boundary check"), with its `--expect-zero` list |

These are the commands of tasks 8.2 and 8.3 of `merge-runtime-split-into-dev` that no workflow runs. `cargo check -p querymt-agent --no-default-features` and the kernel doctest are already covered (`standalone` and "Run doctests"), and `querymt-agent-py` by `test-python-packages.yml`.

Why not on every pull request: `builds` compiles the root twice more with other feature sets, and `boundary` indexes about twenty crates, one after the other (four at once ran a runner out of resources in the first run). The label shows the whole set on a branch before it merges; a change to `extended.yml`, `scripts/generate-types.sh` or `scripts/arch-boundary.py` should carry it.

All three jobs set Rust up with the registry-only key (`cache-key: small-crates`, `cache-targets: "false"`) and sccache, and save no `target/` entry (D11). They block no pull request, so a colder build costs runner time only.

A failed nightly run is red on the `extended-trigger.yml` page of `dev` and GitHub emails the person who last changed the workflow's schedule (the repository's usual place for a failed scheduled run); it names no commit, because a night can hold several, and the run's log names the failing job. A failed labelled run is a red check of the pull request, which no gate waits for.

`querymt-mobile-ffi` is checked without `-D warnings`: it has 23 warnings of its own today, and fixing them is not part of this change. `AGENTS.md` stops saying it is not built in CI.

### D6. Timeouts everywhere

Every job that has steps gets `timeout-minutes`. The value is three times the longest of the job's last ten successful runs, rounded up to a multiple of 5, at least 10. The floor is 5 for a job whose steps only run scripts or API calls and neither build, test, install nor download anything (`changes` is not one: it installs `actionlint` and PyYAML; the gate and `Decide` are). New jobs start at: `changes` 10, gate 5, `knowledge` 30, `boundary` of `test-agent.yml` 10, `builds` 60, `wasm-types` 30, `boundary` of `extended.yml` 60, and are corrected by the same rule after their first runs (task 8.4). Jobs that call a reusable workflow cannot carry a timeout; the jobs inside do.

Steps that only download get a step timeout: tool installs and `pip install` 5 minutes; `cargo fetch` and `cargo hakari disable`, which take minutes, by the job rule from their measured durations (at least 10). This covers all 27 workflows, including publish, release, nightly and build.

`ci-changes.py check` reads the job blocks of every workflow file and fails when one has neither `timeout-minutes` nor `uses`.

### D7. `--locked`

Every `cargo build`, `check`, `clippy`, `test`, `nextest` and `llvm-cov` call in the workflows `ci.yml` calls gets `--locked`. The exception is everything after `cargo hakari disable` in the standalone jobs of `test-agent.yml` and `test-querymt-remote.yml`, which removes the workspace-hack's dependencies from the lock.

### D8. Network failures

- `.cargo/config.toml` gets `[net] retry = 10` and `git-fetch-with-cli = true`. Every cargo call reads it: the workflows that set Rust up without `rust-setup` (`test-providers.yml`, `lint.yml`, `nix.yml`, `renovate-hakari.yml`) and the reusable workflows, which an environment set by `rust-setup` or by `ci.yml` would not reach. It also applies to local builds; there `git-fetch-with-cli` means cargo fetches git dependencies (twelve in the workspace) with the `git` command and the developer's own credentials.
- `docs/requirements.txt` installs `mike` from the archive of one commit (`mike @ https://github.com/squidfunk/mike/archive/<sha>.zip`) instead of `git+https://github.com/squidfunk/mike.git`. pip downloads an archive with its own retries, and the version is fixed. The commit is the head of `squidfunk/mike` when task 6.2 runs, recorded there.

### D9. A consistency check instead of "keep in sync" comments

The `changes` job installs PyYAML 6.0.3 and `actionlint` (a pinned release, its SHA-256 checked), then runs `actionlint` on `.github/workflows/` and `ci-changes.py check`, which fails when:

- a workspace package named `querymt-agent` or `querymt-agent-*` (the Python binding excepted) is missing from the agent area, or the area names a package that is not in the workspace;
- an agent-area package has no `t-` or `cl-` alias whose `-p` names it, or the two aliases disagree on package or features;
- an agent-area package has no flag in `codecov.yml`, or the flag's path is not the package's directory;
- a `reads` or extra path matches no file;
- a job has no timeout (D6).

`scripts/test_ci_changes.py` (`unittest`) also runs there: the affected-set rule on a small fixed graph (normal, dev and build edges; the dev edge not followed), the events table of D2, glob matching, the gate, the knowledge selection, the knowledge key (it changes with a file of a package the tool is built from and with a `reads` path of one; it does not change with a file of `querymt-gpui`, a note or an evidence file), the **reads completeness** (the scan of D2 over the real tree finds no read that needs an entry and has none; on a fixture, an unlisted `include_str!` fails it), and invariants on the real graph (a kernel change selects every feature package and the root; a root-only change selects only the root in the agent area; a `querymt-recipes` change selects `querymt-agent-providers`, `querymt-agent-mesh` and `querymt-agent`; a change to `recipes/catalog.json` selects `querymt-recipes`).

### D10. Base and order

This change applies on `chore/refactor_ci`, stacked on PR #1419 (`chore/clippy_flags` at `8f9b443da`), by the user's decision of 2026-12-19. Its pull request targets `chore/clippy_flags` while #1419 is open, so its diff is this change alone, and `dev` after #1419 merges.

#1419's failures are fixed on this branch, on the user's decision of 2026-12-20 ("fix them"), in commits of their own so that they can be dropped when #1419 fixes them: the `clippy::excessive_nesting` finding in the Linux-only test `shell_with_pending_identity` (`crates/agent-services/src/tools/builtins/shell.rs`, a helper `wait_for_pid_file` takes the loop out; no behaviour changes), and the 18 stale records of `sessions.md` and `profiles.md` (acknowledged after reading the diff: only lint attributes changed in `crates/agent-kernel/src/session/provider.rs` and `crates/agent/src/profiles.rs`). The kernel budget, one line over (49644 against 49643) since #1419, is fixed the same way: `transitions.rs` imports `AccountingError`, and `accounting_failure` takes one line instead of three (`check-agent-kernel.py`: 49643, the allowance is not raised). The no-Rust-source rule of this change has these two files as its exception.

This change edits files the corpus selects (`.github/workflows/test-gpui.yml`, `crates/querymt-gpui/knowledge/development.md`), so under D4 its pull request must acknowledge the records those edits make stale. It does so in its last commit, pushed on its own: the push before it shows `CI` failing in `knowledge` on a real run (the blocking path of D4), and the push with it shows `CI` green once #1419's fixes are in the base.

### D11. Caches: no new `target/` entry, and a cleanup that runs

The quota is full with two `target/` entries and the sccache of four open pull requests (Context). This change adds no `target/` entry and keeps what makes the later pushes of a pull request faster than its first.

| Cache | Written by | After this change |
|---|---|---|
| rust-cache `target/` entries (`agent-test`, `agent-clippy`, `agent-standalone`, `gpui-*`, `querymt-*`, `python-packages`, `providers-test`) | pushes to `dev` | Same keys and writers. A called workflow sees the caller's `github.ref` and event, and no key holds a job id, so the move under `ci.yml` keeps every entry usable |
| rust-cache registry-only (`small-crates`) | pushes to `dev` | Also used by the miss path of `knowledge` (D4) and the three jobs of `extended.yml` (D5); the nightly run is on `dev`, so it may write it |
| sccache | pull requests in their own scope (read-only when they change `Cargo.lock`), pushes to `dev` | Unchanged: the second push of a pull request reuses the first |
| The knowledge tool's executable (D4) | pushes to `dev` and `main`, pull requests | New: one small entry per state of the tool's sources |

**Key rotation at landing.** rust-cache hashes `.cargo/config.toml`, and this change edits it (the aliases, `[net]`). `.cargo/**` is `shared`, so the push that lands this change selects every area, and each job saves an entry under the new hash while the old entries are still there. The old ones are deleted by hand after that run (tasks.md, Workflow follow-up), instead of leaving eviction to choose between them and the pull requests' sccache.

**`cache-cleanup.yml` is rewritten so that it runs.** `pull_request_target` is replaced by three triggers of one job: `pull_request` with `types: [closed]`, a daily `schedule` (01:30 UTC, away from the 22:00 and 03:00 runs), and `workflow_dispatch`. The job has `actions: write`, checks nothing out, and always does the same sweep with `gh`:

- delete every cache whose ref is `refs/pull/<n>/merge` of a pull request that is not open;
- delete every cache whose ref is a branch other than `dev` and `main` (manual runs write there, and only a later manual run on the same branch could read them);
- on `dev`, delete the `knowledge-bin-` entries beyond the three created last.

One sweep, instead of "delete this pull request's caches", keeps the job independent of the event payload, which GitHub documents as empty for merged pull requests. The `closed` trigger deletes at once for pull requests from branches of this repository. The schedule covers what that trigger does not: pull requests from forks (their token cannot delete), pull requests closed while in conflict (no `pull_request` run starts for them), and branch scopes. A run whose token may not delete ends green and says so. The schedule runs from `dev` only, so it starts when this change has landed.

A run deletes at most 600 caches, largest first, so that the listing and the deletions stay within the hourly limit of the job's token (D12); the daily schedule removes the rest.

Not addressed: how much each open pull request holds (1 to 2 GB), and which of the `target/` entries are worth their size (proposal.md, Non-goals). Task 1.4 records the state before, and the follow-up the state after.

Alternative considered for the cleanup: *allow `pull_request_target` with an Actions policy.* It needs a repository setting this change can neither make nor test, for a trigger GitHub restricts because of its risks; the job does not need that trigger.

### D12. Deviations found while applying

Each is a decision of this change that differs from the first text of its design or tasks, with its record.

- **The cleanup deletes at most 600 caches per run, largest first** (D11). The first version had no cap and 8 parallel deletions; it hit the hourly limit of the job's token after about 976 deletions and counted every refused call as a failure (run 50593456360). A run that reaches the limit now ends green and says the next run continues; the daily schedule removes the rest. `records/caches.md`.
- **A pull request's sccache can take most of the quota.** D11 says an open pull request holds 1 to 2 GB; #1428's runs wrote about 4 GB (7.24 GB at the last read) into its own scope, and GitHub evicted the caches of the other open pull requests (#1414, #1416, #1419, #1422, #1321) while it did. Not fixed here; it is the reason for the follow-up on how much a pull request may hold (Non-goals). `records/caches.md`.
- **`.github/actionlint.yaml`** ignores, per file, the findings that were in the workflows before this change (the `freebsd` runner label of `build.yml`, shellcheck findings in five files, a runner notice of `publish-providers.yml`), so that `actionlint` over the directory is clean and a new finding fails the `changes` job. `records/runs.md`, 6.1.
- **`querymt-agent-session-core/test-support`** is in the features of the `t-session-core` and `cl-session-core` aliases: the package's tests do not compile without it. Task 2.1.
- **Pins**: `protobuf==7.36.2` in `boundary` of `extended.yml` (the decoder of `scripts/arch-boundary.py`) and `typeshare-cli` 1.13.4 in `wasm-types`, so that neither moves between runs.
- **Triggers of the extended set** (D5, the user's decision of 2026-12-20): nightly and the label `extended`, not on pushes; `extended-trigger.yml` decides.
- **Selection** (D2, the user's decision of 2026-12-20): a push selects like a pull request, and a note under `<package>/knowledge/` is not a change to its package. `Cargo.lock` diffing is a follow-up.
- **Three workflows also start on a push and skip their jobs**: `test-native-abi-extended.yml`, `test-providers-native.yml` and `extended-trigger.yml` keep their own triggers and decide in a job, so a push shows them as skipped or succeeded without work.
- **Two Rust files** (D10): the fixes of #1419's Clippy and kernel-budget failures.

## Risks / Trade-offs

- [A selection bug skips a job that should run, and the gate counts `skipped` as passing] → The rule is unit-tested; `shared` paths select everything; the nightly run of the extended set and the manual `workflow_dispatch` run cover what a push leaves out; the plan table is in the step summary of every run; `workflow_dispatch` selects everything.
- [A new out-of-package read is added and its package is not selected when the file changes] → The reads completeness test of D9 runs in the `changes` job of every run and fails until the read is listed.
- [The `changes` job fails, for example because cargo cannot read a manifest] → The gate fails with it, so nothing merges unchecked; the cause is in one small job.
- [Check names change, so existing protections or bookmarks by the old names stop matching] → Stated in proposal.md; the user sets protection after this change.
- [A pull request that changes the tool's sources and touches the corpus builds `querymt-agent` once more, without a `target/` cache] → Only on a miss of the executable's key (D4); the registry and sccache are restored; both times are recorded in task 4.3; moving the tool is the named follow-up.
- [The cached executable does not match the sources, because an input of the build is missing from the key] → The key takes the packages from `cargo metadata` and their `reads` paths, which the test of D9 keeps complete; the restore is exact; raising `v1` in the key discards every saved executable.
- [The nightly run does not start until this change is on `dev`, and a failure there has no commit to blame] → The first label run on the pull request proves the set; the run log names the failing job; a night without new commits skips the work.
- [A pull request runs before `dev` has saved the executable for its base] → A miss: the job builds, slower and still correct.
- [The sweep deletes a cache that is still useful] → It touches only closed pull requests, branch scopes no pull request can read, and older executables on `dev`; it never deletes a cache of an open pull request or another entry of `dev`.
- [`knowledge.yml`, `extended.yml` and `extended-trigger.yml` cannot be started by hand before they are on `dev`] → They are verified through `ci.yml`: the pull-request run for `knowledge`, a run of `extended-trigger.yml` started by the label on the pull request, which is possible because it has then run once (tasks 8.1 and 8.3).
- [The knowledge check judges the whole corpus: a pull request that touches one corpus file fails for every stale record in its tree, including those its base made stale; records hash whole files, so an edit that does not change behaviour still makes them stale; two pull requests that are green on their own can leave `dev` stale together] → Every push to `dev` runs the check, so a stale `dev` shows on the merge that caused it; the failure text names the acknowledge command for each finding; `AGENTS.md` describes the rule; a per-record selection is a follow-up with the move of the tool.
- [#1419 is not fixed when this change is verified, so `knowledge` and the kernel boundary job fail on this change's pull request for reasons outside it] → Task 1.1 records #1419's findings by owner; task 8.2 records the green run after the rebase onto #1419's fixes.
- [A timeout from the three-times rule is too tight on a cold cache] → The minimum is 10 minutes, the rule uses the longest of ten runs, and task 8.4 corrects values after the first runs.
- [The glob matching of `ci-changes.py` differs from the knowledge crate's] → `*` stops at `/` and `**` does not; evidence dependency paths are matched exactly and cover the files that matter; a wider match only costs a run.
- [The Codecov CLI behaves differently from the action] → The first run's upload log and the flags Codecov shows for the commit are compared with the last `dev` run of the old steps (task 3.5).
- [`git-fetch-with-cli` changes how local builds fetch git dependencies] → The `git` command is present wherever the repository is cloned, and it uses the credentials the developer already has; stated in proposal.md.
- [Nested reusable workflows hide a skipped area in the checks list] → The plan table says which areas were selected and why.

## Migration Plan

1. Script, data file, tests and aliases land first; nothing calls them yet (group 2).
2. The area workflows get `workflow_call` next to their old triggers, with timeouts and `--locked` (groups 3 to 7). CI still runs the old way.
3. `ci.yml` is added and the old `push` and `pull_request` triggers are removed in one commit, so no push runs both (task 7.2).
4. Verification on this change's pull request: a push that shows the blocking path, the acknowledgement push, and a run of the extended set by the label (group 8). The nightly run starts only after the merge; its first result is the first morning after it.

Rollback is reverting the commit of step 3: the area workflows still have their jobs, and their old triggers come back with it. `scripts/ci-agent-affected.sh` is deleted in step 3, in the same commit, for the same reason.

## Open Questions

- The versions of the Codecov CLI and `actionlint` to pin: the current releases when tasks 3.3 and 7.2 run.
