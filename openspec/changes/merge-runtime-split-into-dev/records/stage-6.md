# Stage 6: merge the `dev` tip `4767bd2ef` (version, changelog, leftovers)

Previous point `e1fda2e0b`; the branch side was `9d5cc25ad` plus the commit of the user's go. `git fetch origin`: `origin/dev` is `4767bd2ef` (#1398), the tip the oracles of 1.4 were taken at, so 8.1 needs no re-take. Command: `tools/gm merge --no-ff --no-commit -X find-renames=30 origin/dev`.

## Conflicts and work list (task 7.1)

The only conflict is `Cargo.lock`: `dev`'s side is taken, then `cargo metadata` adds the branch's packages (D8). The rest merged without a conflict: `dev`'s llama.cpp, recipe, demo, docs and desktop work (146 files from `e1fda2e0b`), the version 1.2.0 (`9e7803379`, `Cargo.toml` and the two `pyproject.toml`) and the changelog. The files of `crates/providers`, `crates/recipes`, `demos`, `recipes`, `scripts/recipes` and `skills` equal `dev`'s after the merge, apart from the leftovers of 7.4 below; `docs` differs from `dev` only by the branch's own pages under `docs/docs/agent/` and `docs/mkdocs.yml` (the split's documentation); `crates/querymt-gpui` differs from `dev` only in `session/failure.rs` (7.4) and `store/mesh_access.rs` (one line of the branch, as since before stage 1).

Work list (`git diff --stat e1fda2e0b 4767bd2ef` over the paths of design D3 rule 2): 1 file.

| `dev` file | Merged into | State | `dev` / merged |
|---|---|---|---|
| `crates/agent-runtime/src/config/tests.rs` | `crates/agent-config/src/config/tests.rs` | merged and read (`the_demo_profile_loads`) | +18 -0 / +18 -0 |

Commits that reached a frozen path during the freeze: none. The freeze started with the stage 1 merge (`8d3e76615`, 2026-12-18 18:04 +01:00). The last `dev` commit on a frozen path is `0b9a49849` (feat(demos): add multiagent with qmacp demos, committed 2026-12-18 00:26 +01:00, before the freeze), which added the test above. The one commit after the freeze started, `9e7803379` (bump to 1.2.0), touches `Cargo.toml`, `Cargo.lock` and the two `pyproject.toml` only.

Gates 1 and 2: the marker searches, `git ls-files crates/agent-runtime` and `rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src` print nothing. `cargo t-config -E 'test(/the_demo_profile_loads/)'`: 1 passed.

## Version (task 7.2)

`[workspace.package] version` 1.2.0 to 2.0.0 (`dev` had 1.2.0); `scripts/sync_python_package_versions.py --write` updated the pins in `crates/py/querymt-py/pyproject.toml` and `crates/py/querymt-agent-py/pyproject.toml` (`--check`: synced); `Cargo.lock` took the new versions. `cargo metadata` reports `querymt-agent-kernel` 2.0.0. The diff of the step also has the 12 capability fixtures of the kernel (`crates/agent-kernel/tests/fixtures/capabilities/*.json`): their `agent.version` is the package version the report states (`extension/report.rs`, `CARGO_PKG_VERSION`), 1.1.0 to 2.0.0; without it the kernel and the root's golden tests fail. `cargo hakari generate`: no change; the hack still differs from `dev`'s only in `libp2p`, `netlink-proto` and `socket2`.

## Changelog (task 7.3)

`CHANGELOG.md` is `dev`'s file, with the branch's entries in its "Unreleased" section, the one above `1.1.0` (`dev` has its own "Unreleased" for 1.2.0 work). `git diff cdf36c9d1 ab69d353f -- CHANGELOG.md` adds two blocks, both under the fork's "Unreleased": 6 lines under "Added" (1 entry) and 580 lines under "Changed" (51 entries); none of their lines is in `dev`'s file, so nothing is dropped as released by `dev`. Each block goes at the end of the same heading of `dev`'s "Unreleased". The automatic merge had put both into `dev`'s `1.1.0` section; the file is rebuilt from `dev`'s by a script, not by hand.

`git diff origin/dev --numstat -- CHANGELOG.md`: 586 added, 0 removed, in two hunks at lines 18 and 38 of `dev`'s file, both before `## 1.1.0` (line 628 now). Every breaking change of the split's proposal has its entry there: mesh wire (session messages), `querymt/capabilities` methods, `querymt/chat` and `querymt/tokenCount`, method-not-found for absent features, the recovery methods without a client connection, shutdown order and waiting, `querymt_agent_runtime::` removed and `querymt_agent::` paths, `AgentBuilder::middleware`, the Cargo features of the removed package, the log targets.

## Leftovers (task 7.4)

- `demos/clips/adhoc-agents/venue-scout.toml`: the comment names `crates/agent-config/src/config/tests.rs` (it said `crates/agent-runtime/src/config/loader.rs`; the test is in the tests module, on `dev` as here).
- `crates/querymt-gpui/src/session/failure.rs`: the doc comment names `agent-kernel` `error.rs` (code -32010).
- `rg -n 'agent[-_]runtime|\b(t|cl)-runtime\b' --glob '!openspec/**' --glob '!CHANGELOG.md' --glob '!Cargo.lock'` prints the two log-filter lines of `crates/agent-kernel/src/lib.rs` (60, 107) and a third line the task did not list: `crates/agent/src/api/agent_tests.rs:4108`, `// ── Delegation in every runtime (unify-agent-runtime group 3)`. It names the archived change `2026-11-19-unify-agent-runtime`, not the package, and is the same on `dev` and at the fork; on the user's decision it stays, as an expected hit.
- The `failure.rs` edit changed a source of the record `row:crates/querymt-gpui/src/session/failure.rs` of `crates/querymt-gpui/knowledge/sessions.md` (a 30th knowledge finding, `evidence_changed`). On the user's decision that one record is acknowledged (`repository_knowledge acknowledge crates/querymt-gpui/knowledge/sessions.md --record row:crates/querymt-gpui/src/session/failure.rs --apply`): one hash in `.qmt/knowledge/evidence/crates/querymt-gpui/knowledge/sessions.md.json`; the row's text is unchanged and still true.

## Gates (task 7.5)

The version touches every package, so gate 3 covers all of them; gates 4 and 6 run for the packages whose files the stage changed.

| Gate | Command | Result |
|---|---|---|
| 3 | the 19 `t-` aliases with `--no-run`; `cargo check -p querymt-agent --all-targets --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote` | no error |
| 4 | `cargo fmt --all -- --check`; `cargo cl-config`, `cl-kernel`, `cl-agent`, `cl-gpui` | pass, no warning |
| 5 | `python3 scripts/check-agent-kernel.py` | passed: 146 files, 49903 production lines (unchanged; no kernel source file changed), 2217 public items, test-support 167. DEV-252 row 6 added and the entry closed at 49903; `scripts/agent-kernel-allowance.json` holds 49903 (its comment says so). |
| 6 | full `t-config`, `t-kernel`, `t-agent`, `t-gpui` | 268, 1385, 808, 1836 passed. The first `t-agent` run had one failure, `runtime_tests::auth_mcp_profiles::strict_scopes_refuse_a_wider_grant` (a request to its local test server on 127.0.0.1 failed after 31 s, under load); the file is unchanged since stage 4, its 8 tests passed three times alone, and the full re-run passed 808. |
| 7 | `cargo hakari verify` | works correctly |

Name list (`tools/nextest-names.sh`, 7059 names): one more than stage 5, `the_demo_profile_loads`; none fewer. 11 oracle names are missing, exactly `oracle/allowed-missing.txt`. Knowledge check (local): the 29 findings of stage 5 (after the acknowledgement above).

The gates ran with `CARGO_INCREMENTAL=0`, as in stage 5.

## Commit, remerge diff, CI (task 7.5)

Merge commit `a682a767f`, tag `merge-stage-6` (local), pushed. `git merge-base --is-ancestor origin/dev HEAD`: succeeds. `gh pr view 1400 --json mergeable`: `MERGEABLE` (head `a682a767f`). `git show --remerge-diff HEAD --stat --format=`: 24 files, +335 -332 (`CHANGELOG.md` 392: the branch's blocks out of `dev`'s `1.1.0` into "Unreleased"; `Cargo.lock` 162; the version in `Cargo.toml`, the two `pyproject.toml` and the 12 fixtures; the two comments of 7.4 and the evidence hash; the records, tasks, DEV-252 and the allowance).

| Run | ID | Result |
|---|---|---|
| Lint at `a682a767f` | [50417367328](https://github.com/querymt/querymt/actions/runs/50417367328) | success |
| Test Agent at `a682a767f` | [50417364443](https://github.com/querymt/querymt/actions/runs/50417364443) | Detect, Clippy, Standalone (upper, lower) success. Tests: `7079 tests run: 7079 passed, 29 skipped` (stage 5: 7078; +1, `the_demo_profile_loads`); doctests success; fails only in the knowledge check, with the 29 findings of the local run (the stage 5 list). No failure the baseline does not have. |

The push also started the pull-request workflows of PR #1400 (task 8.6 reads them on the final head). At the time of this record: Lint, Nix, Test Providers, Test Native Providers, Test Python Packages, Test querymt, Test querymt-remote, Test querymt-gpui, Test qmacp and qmcp, Test querymt-utils/service-client/cli and Documentation Preview success; the native ABI (extended) and Renovate hakari skipped; Test Agent still running.

The user's go for the final gates (task group 8): given ("go ahead").
