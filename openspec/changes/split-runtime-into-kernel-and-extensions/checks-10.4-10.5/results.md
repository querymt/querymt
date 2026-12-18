# Checks 10.4 and 10.5 (check-only round, lean mode)

- Head: `6a2b83714` (worktree based on it; no code change, no edit to `tasks.md` or `deviations.md`).
- Date 2026-12-18, macOS aarch64, `rustc 1.100.1 (20ddd0171 2026-11-25)`, cargo-nextest 0.9.136, typeshare 1.13.4.
- All cargo commands ran with `env -u RUSTC_WRAPPER` (no sccache), `PATH="$HOME/.cargo/bin:$PATH"`, hack enabled (default), in the worktree's own `target/`.
- Logs are in `logs/` (copied from `/tmp/m10-45` with `cp`). `logs/status.tsv` holds command, exit status and wall time of every cargo run; `logs/run.sh` is the runner, `logs/countcheck.sh` the count check, `logs/generate-types-copy.sh` the /tmp copy of the type script (`REPO_ROOT` and `TS_OUT` replaced by sed).
- Result: **every command passed. No failure, no flaky test fired, no rerun was needed.** `git status` after the round shows only this directory (`Cargo.lock` unchanged).
- *Review correction:* the coder's round did not run the named no-remote command of 10.4 (DEV-190/DEV-193); the reviewer ran it at the same head (row 9 below). The coder's façade page counts were wrong (a sort/`comm` collation artifact); corrected below.

## 10.4 commands

| # | Command | Exit | Summary | Log |
|---|---|---|---|---|
| 1 | `cargo t-gpui --no-fail-fast` | 0 | 1665 run, 1665 passed, 9 skipped (77 s) | `t-gpui.log` |
| 2 | `cargo cl-gpui` | 0 | no warning, no error (38 s) | `cl-gpui.log` |
| 3 | `scripts/generate-types.sh` (copy in /tmp, output to `/tmp/m10-45/ts/types.ts`), then `diff -r /tmp/m10-45/ts baseline/typeshare` | 0 / diff 0 | script printed `Done.`; `diff -r` empty (byte-identical `types.ts`) | `typeshare.log` |
| 4 | `cargo build -p qmt-openai --release --target wasm32-wasip1` | 0 | Finished, no warning (12 s) | `wasm.log` |
| 5 | `PYO3_PYTHON=/opt/homebrew/bin/python3.15 cargo check -p querymt-agent-py` | 0 | Finished, 0 warnings (88 s) | `check-py.log` |
| 6 | `cargo check -p querymt-mobile-ffi` | 0 | Finished; 34 warnings, all in untouched or pre-existing code: `querymt-mobile-ffi` 23 (unreachable expression, never-constructed `MobileCredentialStore`, unused imports), `qmt-google` 5, `qmt-deepseek` 3 | `check-ffi.log` |
| 7 | `cargo check -p querymt-agent --no-default-features` | 0 | Finished, 0 warnings (28 s) | `check-nodefault.log` |
| 8 | `cargo test -p querymt-agent-kernel --doc` | 0 | `1 passed; 0 failed; 1 ignored` | `doctest-kernel.log` |
| 9 | `cargo nextest run -p querymt-agent --lib --tests --features dashboard-server,oauth -E 'test(/mesh_section_in_a_build_without_the_mesh_feature/)'` (run by the reviewer, `env -u RUSTC_WRAPPER`, head `6a2b83714` + this records commit) | 0 | `1 test run: 1 passed, 679 skipped` (`config_baseline::mesh_section_in_a_build_without_the_mesh_feature`) | not kept in `logs/` (summary here) |

- macOS: the `zbus-secret-service` and `systemd-credentials` features take effect on Linux only. They were **not exercised** on this machine (the `t-agent` and `cl-agent` runs pass the feature names, which have no effect here).
- Unchanged-code line of 10.4 (DEV-212 point 11): see judgment J3.

### Whole-change façade comparison (rustdoc pages of `querymt-agent`)

Definition used (tasks.md 10.4, DEV-230 answer (a), 9.8 S3 point 6; same method as the 10.3 comparisons): `cargo doc --no-deps -p querymt-agent`, default features, item pages (`find . -name '*.html' | sort` under `target/doc/querymt_agent`), merge base against head. Merge base is `cdf36c9d1` (`git merge-base HEAD main`), taken as a `git archive` snapshot in `/tmp/m10-facade-base` with its own target directory; the head is `6a2b83714` in this worktree.

- Merge base 3426 pages, head 2357 pages. Removed (in base, not in head) **1257** pages (1176 non-index, 81 module `index.html`); added **188** pages (168 non-index, 20 `index.html`). Derived by the reviewer with `grep -Fxvf facade-head.txt facade-base.txt` and the reverse (independent of sort order; `LC_ALL=C sort` + `comm` gives the same). *Correction:* the coder recorded 1279 removed and 210 added; `logs/facade-removed.txt` and `logs/facade-added.txt` both wrongly hold the same 22 pages that are in **both** base and head (`agent/mcp/` 8 pages including its `index.html`, `model/` 13 including its `index.html`, `session/load_snapshot/fn.load_session_snapshot.html`), an artifact of sorting and `comm` under different collations. The two list files are left as committed (records of the coder's run); the counts here are the right ones. Lists: `logs/facade-base.txt`, `logs/facade-head.txt` (correct), `logs/facade-removed.txt`, `logs/facade-added.txt` (each with the 22 extra lines).
- **`grep -E 'PreallocatedWorkspace|first_known_window'` over the four lists: no hit.** Neither `querymt_agent::agent::session_materializer::PreallocatedWorkspace` nor `querymt_agent::middleware::state::first_known_window` is added or removed. (Both are `pub(crate)` on main and gated at the head, as DEV-230 recorded.) The stop condition of the task does not apply.
- Removed pages by top module (corrected): `knowledge` 562, `hooks` 214, `dotagents` 147, `agent` 95, `skills` 81, `control` 66, `delegation` 31, `api` 17, `session` 16, `middleware` 6, `prelude` 5, `profiles` 4, `mcp_auth` 4, `acp` 3, `tools` 2, `slash_commands` 2, root 2 (`struct.AgentConfig`, `struct.LocalAgentHandle`). Added: `agent` 72, `config` 25, `acp` 24, `session` 17, `api` 14, root 10 (`AgentRuntime`, `KernelContext`, `Schedules`, `SchedulesCell`, `extensions`, `extensions_with_workspace`, `local_handle`, `local_handle_with_extensions`, `local_handle_with_schedules`, `local_handle_with_workspace`), `tools` 7, `middleware` 5, `auth` 5, `mcp_auth` 4, `worktree` 3, `prelude` 1, `model_registry` 1. An earlier comparison (deviations.md, the `e4070e9ca` stronger façade check, line 2157) records that the base inlined `querymt_knowledge` pages under `knowledge/repository/`, which explains most of the 562.
- Count before sorting, as the 9.8 S3 point 6 note asks, corrected by the user's "Façade scope" answer point 2 (`message_parts` 765338, blob 1018838): **1257 is the count of removed pages of `cargo doc --no-deps -p querymt-agent` with default features, an upper bound, not the count of lost paths** (188 pages added; a page that moved counts as removed at its old place, and a re-exported crate's pages count as removed although the paths still resolve). The 1257 fall into three groups: **1103** pages under the six crate re-exports (`hooks`, `dotagents`, `skills`, `delegation`, `knowledge/repository`, `agent/remote`; 0 pages at the head under each), **43** under `control/mesh`, `control/remote` and `api/mesh`, and **111** others. Checked at `6a2b83714` against `logs/facade-base.txt` and `logs/facade-head.txt` with `grep -Fxvf facade-head.txt facade-base.txt` (1257 lines; `LC_ALL=C sort` + `comm -23` gives 1257 too): 1103 / 43 / 111 as stated, no difference; the head lists have 0 lines under the six re-export prefixes. **The sorting into "has a CHANGELOG entry" and "none" is not done** and nothing is run for it now (follow-up below).

## 10.5 package checks

Aliases used: `t-<alias>` with `--no-fail-fast` and `cl-<alias>` for each of the 19 packages of `.cargo/config.toml` (the 12 new packages of the split, the kernel, `querymt-agent` with `AGENT_FEATURES`, plus services, sqlite, knowledge, index, protocol-types and core). Rationale: J1.

All 19 `t-*` aliases exit 0 and all 19 `cl-*` aliases exit 0 with 0 warnings (clippy `-D warnings`). `cargo fmt` was not part of this round (no `cargo fmt --all`; no code changed).

### The count check

Definition: tasks.md line 7: bare names (last `::` segment) with multiplicity of `cargo nextest list --message-format oneline` for every agent package (each alias's features), against `baseline/nextest-names.txt` (same bare-name reduction), except the tests named under the tasks that deleted or replaced them. The script is `logs/countcheck.sh` (the same pipeline as `/tmp/m103b/countcheck.sh` of the 10.3 records, with this worktree's path); result in `logs/countcheck-result.txt`.

- 16-alias set (the set of the 10.3 records: agent, kernel, mesh, scheduler, hooks, delegation, acp, middleware, dotagents, providers, skills, worktree, services, core, config, knowledge): **6279 listed, baseline 4173; missing: 11 names; added 2117.**
  - The 10 known names of 4.4/4.5: `clear_allowed_tools_serializes`, `clear_denied_tools_serializes`, `set_allowed_tools_serializes`, `set_denied_tools_serializes`, `set_provider_message_serializes`, `set_tool_policy_serializes`, `test_ext_method_returns_null`, `test_ext_notification_succeeds`, `test_subscribe_events_reemits_workspace_index_ready_if_already_ready`, `test_subscribe_events_without_relay_in_dht_returns_error`.
  - Plus the one replaced by name under the Q8 note of 10.3: `delegate_assignment_ext_requests_register_session_ownership` (replaced by `session_ext_requests_register_session_ownership`).
  - These are exactly the names the task text allows. The added count 2117 equals the figure recorded at `74bb095e2` (deviations.md DEV-229 section 16). The second Q8 rename (`models_or_refresh_...`) is not in the baseline, so it does not show as missing.
- 19-alias set (the 16 plus sqlite, index, protocol-types): 6957 listed, same 11 missing names, 2795 added. The three extra packages hold no baseline name.
- **The count check passes** (exactly the 10 known names and the one rename are missing, nothing else).

### Final test count per package next to the 1.2 counts

1.2 (tasks-archive.md, Task 1.2 "Result"): `querymt-agent-runtime` (`RUNTIME_FEATURES`) **3541**, `querymt-agent` (`AGENT_FEATURES`) **632**, 4173 names in all. The runtime no longer exists: its tests are now spread over the packages below, and 2117 tests were added since the baseline (the unit tests of the split, new tests of the later tasks). "Run" is the tests the alias ran (all passed); "listed" is the `nextest list` count of the count check; the difference is `#[ignore]`d and filtered tests (skipped).

| Package (alias) | Run, passed | Skipped | Listed | 1.2 count |
|---|---|---|---|---|
| `querymt-agent-kernel` (`t-kernel`) | 1305 | 8 | 1305 | runtime 3541 (as a whole) |
| `querymt-agent-mesh` | 482 | 8 | 482 | (in runtime) |
| `querymt-agent-scheduler` | 44 | 0 | 44 | (in runtime) |
| `querymt-agent-hooks` | 52 | 1 | 52 | (in runtime) |
| `querymt-agent-delegation` | 289 | 0 | 289 | (in runtime) |
| `querymt-agent-acp` | 342 | 1 | 342 | (in runtime) |
| `querymt-agent-middleware` | 166 | 0 | 166 | (in runtime) |
| `querymt-agent-dotagents` | 238 | 0 | 238 | (in runtime) |
| `querymt-agent-providers` | 143 | 0 | 143 | (in runtime) |
| `querymt-agent-skills` | 245 | 1 | 245 | (in runtime) |
| `querymt-agent-worktree` | 38 | 0 | 38 | (in runtime) |
| `querymt-agent-config` | 267 | 1 | 267 (266 lib + 1 `config_all_sections`) | (in runtime) |
| `querymt-agent-services` | 1172 | 4 | 1172 | (in runtime) |
| `querymt-agent-core` | 237 | 0 | 237 | (in runtime) |
| `querymt-agent-knowledge` | 451 | 0 | 451 | (in runtime) |
| `querymt-agent-sqlite` | 372 | 1 | 372 | (not in 1.2) |
| `querymt-agent-index` | 162 | 1 | 162 | (not in 1.2) |
| `querymt-agent-protocol-types` | 144 | 0 | 144 | (not in 1.2) |
| `querymt-agent` (`t-agent`, `AGENT_FEATURES`) | 808 | 3 | 808 (674 lib + 125 `it` + 9 `embedded_ui`) | **632** |
| `querymt-gpui` (`t-gpui`, 10.4) | 1665 | 9 | not part of the count check | not in 1.2 |
| Sum of the 16 count-check aliases | 6279 listed | | 6279 | 4173 |

For these packages "Run" equals "Listed" (the skipped tests are not in the oneline list; the reason was not checked, it does not affect the count check); the listed figure is the one the count check compares.

## Judgments (lean mode, one line each)

- J1: "every new package and `querymt-agent`" was read as every `t-<alias>` and `cl-<alias>` of `.cargo/config.toml` except gpui (19 packages), because the alias list is the repository's own and the extra packages (services, sqlite, knowledge, index, protocol-types, core) are cheap; the count check uses the 16-alias set of the 10.3 records as the comparable figure and also reports the 19-alias set.
- J2: the count check allows exactly the 10 known names plus the Q8 rename `delegate_assignment_ext_requests_register_session_ownership`, because task 10.3's Q8 note says it differs by exactly these; no other difference appeared.
- J3: DEV-212 point 11 ("no line changed under `crates/querymt-mobile-ffi`, `crates/py/querymt-agent-py`, `crates/agent/examples` since 9.7"): measured against `fe44b89f0` (9.7 commit 4 of 4) to head: `querymt-mobile-ffi` and `querymt-agent-py` have no change; `crates/agent/examples/from_config.rs` has 4 lines changed (usage text only, dropping `--features oauth` from the help lines) by `52b6f4ca8` (task 9.8, a later task than 9.7), so the literal reading "no line changed since 9.7" does not hold for that one example file; judged not a failure because the change is help text by 9.8, not an internal package name or API use. The manifests of the two binding packages name only `querymt-agent` (path, `default-features = false`), and no source under the three paths names a `querymt_agent_<internal>` package (grep: no hit). Reported for the reviewer to rule.
- J4: the whole-change façade comparison used the merge base `cdf36c9d1` against the head `6a2b83714`, default features, as the DEV-230 comparisons did; the page-level count of lost paths (1279) is reported and not sorted (the 9.8 S3 note says the sorting waits for the user).
- J5: the 34 warnings of `cargo check -p querymt-mobile-ffi` are in `querymt-mobile-ffi`, `qmt-google` and `qmt-deepseek`, code this change did not touch beyond the 14 lines of 9.7 (`crates/querymt-mobile-ffi/src/{agent,lib}.rs`); the task asks for `check` to pass, not for no warnings, so it passes.
- J6: `t-<alias>` runs used `--no-fail-fast` (as earlier rounds did); a test that failed would have been rerun once if it was on the flaky list. None failed.
- J7: the `qmt-openai` wasm build wrote to the worktree's `target/` only; no sccache and no hakari command was used.

## Review rulings (lean mode, one line each; reviewer over `007b60e2b`)

- J1 accepted: "every new package and `querymt-agent`" covered by all 19 aliases; the count check's literal set ("every agent package that exists", tasks.md line 7) is the 19-alias set, which also shows exactly the 11 allowed missing names.
- J2 accepted: the allowed set is the 10 names of the earlier count-check records (deviations.md:876, :1874; six `*_serializes` and two `test_subscribe_events_*` of 4.4/4.5, `test_ext_method_returns_null`/`test_ext_notification_succeeds` of 7.11) plus the 10.3 Q8 rename (tasks.md 10.3 Q8 note; deviations.md:4088 records the same 11 and the 2117 added at `74bb095e2`).
- J3 accepted: the four `from_config.rs` lines changed by `52b6f4ca8` are the user's 9.8 Q9 answer point 2a (deviations.md:2353, "strings only; no other line of the example changes"; build record DEV-217 table row R8, deviations.md:2532), a later user ruling that sanctions exactly this edit; no other line under the three paths changed since `fe44b89f0` (`git diff --stat`), so DEV-212 point 11 holds with that sanctioned exception.
- J4 accepted, with the counts corrected above (1257/188, not 1279/210).
- J5 accepted: the 23 + 5 + 3 warnings are the recorded baseline of the no-dev builds (deviations.md:3963); 10.4 asks only that `cargo check` pass.
- J6 and J7 accepted.
- Façade scope: 10.4 requires (DEV-230) the two-path check, which passes, and (DEV-217 point 6) the count of lost paths reported before sorting; the sorting against `CHANGELOG.md` is out of this round's scope and waits for the user's scope decision, which the records round that ticks 10.4 must ask for with the corrected count 1257.
- CodeRabbit (`--committed --base-commit 6a2b83714`), 4 findings: the façade-list contradiction is valid and corrected here; the three script findings (`2>/dev/null` in `countcheck.sh`, fixed worktree path, missing `mkdir` of `/tmp/m10-45`) are about one-off record scripts that ran successfully and are not reused; no listing failed (each package's listed count equals its run count), so they change no result. Not fixed (logs are not edited in this round).

## Not done in this round (by the instruction)

- No ticks in `tasks.md`, no DEV entry in `deviations.md` (a later records round).
- The sorting of the lost façade paths against `CHANGELOG.md` (the user decides the scope first).
