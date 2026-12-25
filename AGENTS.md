# AGENTS.md

## Working Rules

- Keep changes minimal and focused; avoid drive-by refactors and unrelated cleanup.
- Preserve existing staged, unstaged and untracked work.
- Keep this file limited to durable, repository-wide guidance. Do not automatically
  append task-specific corrections.
- Never write to, migrate, replace or delete the user's existing session database.
  Use a fresh test database or an online backup made through a read-only source
  connection; all test writes stay in the test database.
- Never stop or restart user-run QueryMT services or pre-existing `qmtcode` processes.
  Use separate test instances and stop only processes created for the current test.

## Repository Overview

- Workspace members and toolchain are defined in `Cargo.toml` and `rust-toolchain.toml`.
- `querymt`: core library; `querymt-cli`: the `qmt` CLI.
- Agent packages, bottom to top (Cargo enforces the layering):
  - `querymt-agent-core`: plain types, events, config contracts, storage traits.
  - `querymt-agent-index`, `querymt-agent-knowledge`: code index and repository knowledge.
  - `querymt-agent-sqlite`: SQLite session and knowledge storage (the only `rusqlite` user).
  - `querymt-agent-services`: accounting, worktrees, snapshots, export, built-in tools.
  - `querymt-agent-config` (`crates/agent-config`): configuration (every section type,
    loading, validation, the JSON schema) and session templates. Depends on core,
    knowledge and services; the kernel depends on it.
  - `querymt-agent-kernel` (`crates/agent-kernel`): agent handle, session actors, the
    extension contract and ports, the turn loop, MCP connections, compaction, snapshots and
    undo. Feature: `test-support`.
  - Feature packages, `crates/agent-<name>`: `querymt-agent-mesh`, `-worktree`,
    `-delegation`, `-skills`, `-dotagents`, `-hooks`, `-scheduler`, `-providers`,
    `-middleware`, `-acp`. Each depends on the kernel and the packages below it; the one
    edge between two is dotagents -> skills; the allowed edges are in
    `scripts/agent-kernel-allowance.json`.
  - `querymt-agent`: the composition root and the consumers' one path (`querymt_agent::…`),
    plus the runner, quorum, profiles, WebSocket server, examples and the embedded
    dashboard. `remote` adds the mesh package; `oauth` and `plugin-loaders` forward to the
    providers package.
- Applications, the Python and mobile bindings, the examples and the user pages under
  `docs/` name `querymt_agent::` only; packages below the root name an item's home package.
- Test the package you changed with its alias. For a change in the kernel, config or a
  package below them, also run the feature packages that use what you changed, and
  `cargo t-agent --no-run`; CI runs every package above the change. For facade or
  downstream changes (`querymt-agent-py`, `querymt-mobile-ffi`, examples) also test
  `querymt-agent`. `python3 scripts/check-agent-kernel.py` checks the kernel boundary; adding
  a feature package is described in `docs/docs/agent/extensions.md`. Log targets carry the
  crate prefix (`querymt_agent_kernel::…`); `RUST_LOG=querymt_agent=debug` covers every agent
  crate.
- `querymt-remote`: shared mesh and remote-provider primitives.
- `querymt-service-client`: service OAuth and API client primitives, not a server.
- Provider crates live under `crates/providers/`.
- Branches: `dev` is the default branch, where development happens; open pull
  requests against it. `main` holds released code only: it is fast-forwarded to
  `dev` (never squash-merged; the release gate checks ancestry) at release time
  and tagged `vX.Y.Z`. Nightly and scheduled CI run on the default branch (`dev`).
- `querymt-gpui` (`crates/querymt-gpui`): QueryMT Desktop, the GPUI desktop and web
  client. One binary crate (tests live in the bin target, so use `--bins`) that talks
  to agents only over ACP and uses `querymt-agent-session-core` by path. It is not a
  default member and builds for `wasm32-unknown-unknown` too; Linux builds need GPUI's
  system libraries (devShell, or the apt list in `.github/workflows/test-gpui.yml`).
  A change to `querymt-agent-session-core` or `querymt-agent-protocol-types` must keep
  `cargo t-gpui` green. Its own notes are in `crates/querymt-gpui/knowledge/`.

## Development Environment

- Detect Nix first. When available, use the project devShell (`nix develop` or
  `nix develop -c <command>`); an active project direnv shell is sufficient.
- Without Nix, use the supported native toolchain and dependencies. Check `flake.nix`
  for supported Nix platforms; diagnose setup failures rather than silently
  switching toolchains or environments.
- Leave `CARGO_INCREMENTAL` unset for local work. `CARGO_INCREMENTAL=0` makes every
  agent-crate edit cost about 60 s more (75-79 s instead of 8-16 s for the facade test
  build, November 2026), and `CARGO_INCREMENTAL=1` makes `RUSTC_WRAPPER=sccache` refuse
  to run ("incremental compilation is prohibited"). Unset gives incremental builds for
  workspace crates while sccache still caches dependencies. Incremental caches grow
  `target/`; run `scripts/clean-target.sh` (`--all` removes all of `target/debug`).
- `crates/workspace-hack` (`querymt-workspace-hack`) is managed by `cargo hakari`
  (config in `.config/hakari.toml`); it unifies third-party features across the agent
  stack so switching between the aliases below does not recompile dependencies. After
  changing dependencies or features, run `cargo hakari generate` and
  `cargo hakari manage-deps` (`cargo install cargo-hakari --locked`); the `Lint`
  workflow runs `cargo hakari verify` on every pull request. Provider crates and `querymt` must not depend on it (wasm32).
- `querymt-agent` has dev-dependencies on `querymt-agent-kernel` and the packages below and
  beside it with `test-support` (its tests in `src/runtime_tests/`,
  `src/acp/websocket_tests.rs` and `tests/` need their fixtures). That is why those
  packages are built in a second variant for the root's tests; removing a `test-support`
  edge means moving those tests or their helpers.
- Run the commands below from the repository root inside the selected environment.

## Validation

- After Rust edits, run `cargo check` for the smallest affected package and relevant
  features. Run `cargo fmt` only after that check passes.
- Use focused red/green tests where applicable: demonstrate the actual failure,
  then verify the fix. Each added case must protect a distinct required behavior
  or real regression; prefer extending existing tests and fixtures.
- Do not add tests solely to prove deleted functionality stays deleted, repeat
  implementation logic or constants, or multiply equivalent input combinations.
  Avoid brittle assertions on incidental values and unrelated lifecycle checks.
- Keep test scaffolding proportional to the change. Reuse existing checks before
  adding helpers, dependencies or frameworks; moving excess into another file
  is not simplification. Trim redundant cases without weakening the real regression.
- Start with package-scoped checks; replace `<package>` and `<test_filter>`:
  ```sh
  cargo check -p <package>
  cargo nextest run -p <package> <test_filter>
  cargo fmt -p <package> -- --check
  cargo clippy -p <package> --all-targets -- -D warnings
  ```
  Use `cargo nextest run`, not `cargo test`. nextest skips doctests, so run
  `cargo test -p <package> --doc` when doc examples change. If cargo-nextest is
  not installed, say so and fall back to `cargo test` with the same scope.
- Agent packages have aliases in `.cargo/config.toml` that use the CI feature sets, so
  runs share build artifacts: `cargo t-<pkg> [filter args]` (nextest) and
  `cargo cl-<pkg>` (clippy, `-D warnings`), where `<pkg>` is the package name without
  `querymt-agent-`: `t-kernel`, `t-mesh`, `t-config`. Three differ: `agent` is
  `querymt-agent`, `protocol` is `querymt-agent-protocol-types`, and
  `querymt-agent-session-core` has none. The list is the `[alias]` table of
  `.cargo/config.toml`. For example `cargo t-kernel -E 'test(/compaction/)'`.
  `agent` uses `dashboard-server` (dashboard code, placeholder page), so it never builds
  the wasm UI and needs no `QMT_UI_DIST` (see Dashboard Boundary).
  Loop: test the package you changed with its `t-<pkg>` alias, and build the facade
  (`cargo t-agent --no-run`) before pushing. Measured edit cost with incremental on
  (2026-12-18; a one-line shift in one function, then `cargo t-agent --no-run`): 16-17 s
  for an edit in the kernel, `agent-mesh`, sqlite, services or the facade, 11 s in
  `agent-delegation`, 12-13 s in `agent-acp`, and 21-22 s in core (everything above core
  rebuilds). The edited package's own `cargo t-<pkg> --no-run` takes 6-11 s (measured:
  kernel, mesh, delegation, ACP). An edit in a feature package does not rebuild the
  kernel (`cargo t-kernel --no-run` afterwards: 1.3-1.4 s); after a kernel edit, the test
  build of a package that depends on it takes 7-15 s (measured: mesh, delegation, skills,
  ACP). Use `scripts/measure-agent-edit-loop.sh` to reproduce the numbers.
- A trait that another crate uses as `dyn` (`SessionStore`, `EventJournal`, `Tool`,
  `AgentHandle`, `TokenEstimator`, ...) lives in its own file, re-exported from the old
  module. A line shift above such a trait costs 50-68 s in the facade build (measured on
  11 traits), against 10-16 s once it has its own file. Keep new `dyn` traits out of
  files with other frequently edited code, and do not add code above them in their file;
  editing the trait itself still rebuilds everything above it.
- CI has one entry workflow, `.github/workflows/ci.yml`, and one check to require,
  `CI` (the last job of that workflow; `Regenerate workspace-hack` is the other). Its
  `changes` job runs `actionlint`, `python3 scripts/ci-changes.py check` and the unit
  tests of the selection (`scripts/test_ci_changes.py`), then `ci-changes.py plan`,
  which derives what runs from the workspace's dependency graph (`cargo metadata`) and
  `scripts/ci-areas.json`: the `shared` paths that select everything, the `reads` (files
  a package reads outside its own directory), and the areas with their packages and
  standalone checks. A change reaches the packages that depend on it, and the packages
  with a dev-dependency on any of those (dev edges are not followed further): a sqlite
  change retests services and the kernel, not config. Mirror that locally. A test scans
  the tree for `include_str!`, `include_bytes!`, `#[path]` and `CARGO_MANIFEST_DIR` reads
  that leave their package's directory and fails when one needs a `reads` entry and has
  none: add the entry. The plan table of each run is in its step summary. One job per
  area calls the workflow of that area; a job that is not selected is skipped and passes
  the gate.
- The kernel boundary (`scripts/check-agent-kernel.py`, `scripts/count-test-support.py`)
  is its own job, `Kernel boundary`, in `test-agent.yml`: a failure there no longer skips
  Clippy, the standalone builds or the tests. Standalone builds run with the
  workspace-hack disabled (`cargo hakari disable`, never commit the result) so a package
  that forgets a feature it needs fails.
- Repository knowledge is the job `knowledge` (`knowledge.yml`): it runs
  `repository_knowledge --root . check` on every push to `dev` and `main` and on a pull
  request that changes a file the corpus selects (the globs of `.qmt/knowledge.toml`, a
  dependency path named in an evidence file, `.qmt/**`, or the tool's sources). It
  blocks, and `check` judges the whole corpus: any stale record in the tree fails a pull
  request that touches the corpus, including records its base made stale. Read the
  changed source against the note, then acknowledge the record in the same pull request
  (`repository_knowledge acknowledge <document> --record <key> --apply`; the job prints
  the commands). The job caches the tool's executable under a hash of the sources it is
  built from, so a change that touches none of them runs without a build.
- `querymt-mobile-ffi`, the wasm32-wasip1 build of `qmt-openai`, type generation
  (`scripts/generate-types.sh`), the root's test without the mesh feature and the
  architecture boundary (`scripts/arch-boundary.py`) are the extended set
  (`extended.yml`). It is not part of `ci.yml`: `extended-trigger.yml` runs it every
  night at 02:30 UTC when `dev` moved, on a pull request that carries the label
  `extended` (add it to a change to the set itself, the root's feature sets or the
  boundary), and by hand. A failed nightly run is red on the workflow's page, not on a
  commit. `querymt-mobile-ffi` is checked there without `-D warnings`.
- Cargo runs with `--locked` in the CI workflows, except after `cargo hakari disable`.
  `.cargo/config.toml` has `[net] retry = 10` and `git-fetch-with-cli = true` for every
  cargo call (locally too: git dependencies are fetched with the `git` command and your
  credentials). Every CI job has a timeout (`ci-changes.py check` fails without one).
- Caches: the repository's cache quota is full, so the CI jobs add no new `target/`
  entry. The new jobs use the registry-only rust-cache key (`small-crates`) and sccache,
  and `knowledge` saves one small executable per state of the tool's sources.
  `cache-cleanup.yml` deletes the caches of closed pull requests and of branch scopes
  (on a pull request's close and daily), and the `knowledge-bin-` entries of `dev` beyond
  the newest three.
- Expand validation to affected consumers and feature combinations. Consult the
  relevant `.github/workflows/` file for CI commands/features and `.config/nextest.toml`
  for test timeouts.
- Whole-workspace checks are optional broader validation, not the default iteration
  loop. Native providers can require expensive builds or model downloads; inspect
  their workflows before selecting tests. Do not apply `--all-features` indiscriminately.
- Report checks actually run, failures and remaining gaps. Do not describe partial
  validation as complete. Documentation-only edits do not require a Rust build.

## Dashboard Boundary

- The `dashboard` feature embeds QueryMT Desktop web: `crates/agent/build.rs` builds
  `crates/querymt-gpui` for `wasm32-unknown-unknown` (profile `release-gpui-web`, in
  `target/querymt-gpui-web`). The app lives here and is changed in the same pull
  request when a backend change needs it. The Tauri `querymt-desktop` repository is
  separate; report required follow-up there instead of expanding into it.
- `dashboard-server` is the dashboard server code (routes, same-origin ACP guard,
  `--dashboard`) with a placeholder page from `crates/agent/dashboard-placeholder/`.
  Use it for backend checks and tests (`t-agent`/`cl-agent` do). `dashboard` adds the
  embedded UI; `QMT_UI_DIST` points it at a prebuilt UI directory instead of the wasm
  build. The real embed path is checked by `test-gpui.yml` (dashboard-embed).

## Code Conventions

- Follow surrounding code, rustfmt and existing error conventions.
- Use the surrounding crate's `log`/`tracing` conventions for diagnostics; preserve
  intentional CLI/protocol output. Include useful failure context without secrets.
- Implement backward compatibility only when explicitly requested by the user.
  Do not add compatibility layers or preserve legacy behavior by default. If a change
  appears to require backward compatibility, flag it for user review before implementing it.
- SQLite schema changes (`crates/agent-sqlite/src/session/schema.rs`) need a new migration in
  `crates/agent-sqlite/src/session/sqlite_storage/migrations.rs`; `init_schema` only covers fresh
  installs. Never edit a released migration. The schema drift test enforces this.
- Draw diagrams (flows, sequences, state machines, architecture) as ` ```mermaid `
  code blocks, never as ASCII art or box drawings. This applies to docs, OpenSpec
  artifacts and Markdown in general; `docs/mkdocs.yml` renders mermaid.

## Lint Guardrails

The 20 agent packages (`querymt-agent*`) keep their functions, types and attributes small
through clippy lints, so a feature does not grow into one unreviewable blob. `cargo cl-<pkg>`
and the Clippy job of `test-agent.yml` run them with `-D warnings`; a new violation fails the
pull request.

- Each package's `src/lib.rs` starts with the lint block; its `clippy.toml` holds the
  thresholds: `too-many-lines-threshold` (200 in `agent`, `-acp`, `-delegation`, `-index`,
  `-kernel`, `-knowledge`, `-mesh`, `-sqlite`; 150 elsewhere), `excessive-nesting-threshold`
  (6), and `inherent-impl-lint-scope = "file"` (an `impl` split over files is fine, two in
  one file are not). Never raise a threshold: split the code. When a package has no
  `too_many_lines` suppression left, lower its threshold to 150.
- Checked in production code (not in `cfg(test)` builds): `too_many_lines`,
  `excessive_nesting`, `large_futures`, `struct_excessive_bools`, `fn_params_excessive_bools`.
  Checked everywhere: `multiple_inherent_impl`, `allow_attributes`,
  `allow_attributes_without_reason`, `dbg_macro`, `todo`. `too_many_arguments` (the default
  limit of 7) is `forbid`den in the packages that have no suppression left, so a new one is a
  compile error there; `querymt-agent-core` cannot (`mockall` generates an `allow`).
- Fix the code. Suppress only with `#[expect(<lint>, reason = "..")]`, never `#[allow]`: an
  `expect` fails the build once the code no longer needs it, so the suppressions only
  shrink. The existing ones say `baseline debt; split, do not copy`; they are the list to
  work down, and a PR that fixes one removes its attribute. Do not add one to new code.
- A lint that fires in some build configurations only (feature sets, test versus non-test)
  cannot be an `expect`: it would be unfulfilled in the others. Use
  `#[allow(<lint>, reason = "..")]` and put `#[expect(clippy::allow_attributes, reason = "..")]`
  next to it, under the same `cfg_attr` condition; on a `use` add `clippy::useless_attribute` to
  the `allow`; inside a `macro_rules!` body, where Rust 1.101 no longer reports
  `allow_attributes`, add that lint to the `allow` instead of using an `expect`; on an item that derives, one `#![expect(clippy::allow_attributes, ..)]` on the module,
  because `derive` copies the `allow` onto its generated impls.
- Only the configurations CI runs are held to zero warnings (`cargo cl-<pkg>`, which use the
  features of `.cargo/config.toml`). Another feature set, such as `querymt-agent` with
  `--no-default-features`, can report an unfulfilled `expect` for `large_futures`.
- `scripts/check-agent-kernel.py` does not count lint attributes (or the comments above them)
  in the kernel's line budget.
