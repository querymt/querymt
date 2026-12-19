# Final gates (task group 8)

- Head: `89d92d61b` (merge stage 6 `a682a767f` plus its CI record). `origin/dev` `4767bd2ef`, the tip the oracles of 1.4 were taken at, so 8.1 compares against them as committed (no re-take).
- Date 2026-12-19, macOS aarch64, `rustc 1.100.1 (20ddd0171 2026-11-25)`, cargo-nextest 0.9.136, typeshare 1.13.4. Cargo ran with `CARGO_INCREMENTAL=0` and sccache, in the merge worktree's `target/`.
- Logs and the status file were written to `/tmp/mrs/final/` (not committed; the figures are below).

## Oracle checks (task 8.1)

| Check | Result |
|---|---|
| Names: `tools/nextest-names.sh` (19 aliases; 7059 names) against `oracle/dev-nextest-names.txt` (6794), by multiset (count per name) | 11 names of `dev` are missing, each once, and they are exactly `oracle/allowed-missing.txt` (each listed once): the 10 known names of the split's 4.4/4.5 and 7.11 and its 10.3 Q8 rename. No other name is missing, and no name is missing fewer or more times than allowed. The stage records list no further rename (stage 4's `dev` rename is on both sides). |
| Types: `scripts/generate-types.sh`, then `diff oracle/dev-types.ts target/generated/types.ts` | empty |
| Capabilities: `git diff ab69d353f HEAD -- crates/agent-kernel/tests/fixtures/capabilities` (the branch before the merge against the merged head) | 12 files, each with exactly the two changes `oracle/dev-capabilities.diff` and `dev`'s version bring: `"steering_discard": true` added after `"steering": true`, and `agent.version` 0.6.0 to 2.0.0. Nothing else. The golden tests that compare the reports with the files pass (kernel and `t-mesh`, `t-agent` below). |

## Aliases and repository checks (task 8.2)

Every `t-<alias>` ran with `--no-fail-fast`; every `cl-<alias>` is `-D warnings`. All exit 0; no clippy warning; no test failed, none was re-run.

| Package (alias) | Run, passed | Skipped | Split 10.5 (`6a2b83714`) | Change |
|---|---|---|---|---|
| `querymt-agent` (`t-agent`, `AGENT_FEATURES`) | 808 | 3 | 808 | 0 |
| `querymt-agent-kernel` | 1385 | 8 | 1305 | +80 |
| `querymt-agent-mesh` | 486 | 8 | 482 | +4 |
| `querymt-agent-scheduler` | 44 | 0 | 44 | 0 |
| `querymt-agent-hooks` | 52 | 1 | 52 | 0 |
| `querymt-agent-delegation` | 290 | 0 | 289 | +1 |
| `querymt-agent-acp` | 342 | 1 | 342 | 0 |
| `querymt-agent-middleware` | 167 | 0 | 166 | +1 |
| `querymt-agent-dotagents` | 238 | 0 | 238 | 0 |
| `querymt-agent-providers` | 144 | 0 | 143 | +1 |
| `querymt-agent-skills` | 245 | 1 | 245 | 0 |
| `querymt-agent-worktree` | 38 | 0 | 38 | 0 |
| `querymt-agent-services` | 1186 | 4 | 1172 | +14 |
| `querymt-agent-sqlite` | 372 | 1 | 372 | 0 |
| `querymt-agent-knowledge` | 451 | 0 | 451 | 0 |
| `querymt-agent-index` | 162 | 1 | 162 | 0 |
| `querymt-agent-protocol-types` | 144 | 0 | 144 | 0 |
| `querymt-agent-core` | 237 | 0 | 237 | 0 |
| `querymt-agent-config` | 268 | 1 | 267 | +1 |
| Sum of the 19 | 7059 | | 6957 | +102 |

The sum equals the name list of 8.1 (7059). The difference to 10.5 is `dev`'s new tests of the six stages and the branch's commits after `6a2b83714`; it was not split by origin (the name check of 8.1 is the test of completeness).

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | exit 0 |
| `cargo hakari verify` | exit 0 |
| `python3 scripts/check-agent-kernel.py` | exit 0: 146 files, 49903 production lines (the allowance), 2217 public items, 167 test-support items |
| `python3 scripts/count-test-support.py` | exit 0: gated modules 9108 lines, gated single items 265 lines, modules with tests 0 (+1 pinned exception) |

macOS: the `zbus-secret-service` and `systemd-credentials` features take effect on Linux only. They were **not exercised** here (`t-agent` and `cl-agent` pass the feature names, which have no effect on macOS); CI's Linux jobs build them (8.6).

## Downstream and special builds (task 8.3)

| Command | Exit | Result |
|---|---|---|
| `cargo t-gpui --no-fail-fast` | 0 | 1836 run, 1836 passed, 10 skipped (split 10.4: 1665) |
| `cargo cl-gpui` | 0 | no warning |
| `cargo build -p qmt-openai --release --target wasm32-wasip1` | 0 | no warning |
| `PYO3_PYTHON=/opt/homebrew/bin/python3.15 cargo check -p querymt-agent-py` | 0 | no warning |
| `cargo check -p querymt-mobile-ffi` | 0 | the recorded baseline warnings of the split (10.4 J5): `querymt-mobile-ffi` 23, `qmt-google` 5, `qmt-deepseek` 3 |
| `cargo check -p querymt-agent --no-default-features` | 0 | no warning |
| `cargo test -p querymt-agent-kernel --doc` | 0 | `1 passed; 0 failed; 1 ignored` |
| `cargo nextest run -p querymt-agent --lib --tests --features dashboard-server,oauth -E 'test(/mesh_section_in_a_build_without_the_mesh_feature/)'` | 0 | 1 run, 1 passed |

## Documentation pages of `querymt_agent` (task 8.4)

`cargo doc --no-deps -p querymt-agent`, default features, on both sides; item pages are `find . -name '*.html'` under `target/doc/querymt_agent`, compared with `LC_ALL=C sort` and `comm`. Old side: the `dev` tip `4767bd2ef` (the oracle worktree, clean); new side: the merged head.

- `dev` 3433 pages, merged 2366 pages. Removed (on `dev`, not merged) **1257** pages (80 module `index.html`); added **190** pages (21 `index.html`). The split's own comparison against its merge base (10.4, corrected): 3426 and 2357, removed 1257, added 188.
- Removed by top module: `knowledge` 562, `hooks` 214, `dotagents` 147, `agent` 95, `skills` 81, `control` 66, `delegation` 31, `api` 17, `session` 16, `middleware` 6, `prelude` 5, `profiles` 4, `mcp_auth` 4, `acp` 3, `tools` 2, `slash_commands` 2, root 2. Added: `agent` 72, `config` 25, `acp` 24, `session` 19, `api` 14, root 10, `tools` 7, `middleware` 5, `auth` 5, `mcp_auth` 4, `worktree` 3, `prelude` 1.
- `querymt_agent/middleware/struct.ContextPolicy.html` exists on the merged side (and on `dev`).
- Sorting the removed paths against `CHANGELOG.md` is not done here (proposal, Non-goals).

## Validation (task 8.5)

`openspec validate merge-runtime-split-into-dev --strict`: valid. `openspec validate split-runtime-into-kernel-and-extensions --strict`: valid.

## Pull-request checks (task 8.6)

Head `ad9736ac1` (pushed; PR #1400 `MERGEABLE`). `gh pr checks 1400`: 39 checks; 31 success, 7 skipped (the native ABI extended, native providers' three provider jobs, the hakari bot, the preview cleanup), 1 failure.

- **The failure: Test Agent / Tests** ([run 50422786612](https://github.com/querymt/querymt/actions/runs/50422786612)). Its tests pass: `7079 tests run: 7079 passed, 29 skipped`, doctests ok. The failing step is "Check repository knowledge corpus", with the 29 findings of the baseline (`records/baseline.md` "Baseline CI"), identical to the local run of stage 6. Its fix is the split change's re-acknowledgement of the knowledge evidence, which the proposal places after this change (no code change may follow it). 8.6's "no failing check" therefore cannot hold for this step without that step; the user accepted it as the known exception (decision of 2026-12-19: "Accept as known exception").
- Runner failures, re-run, not code: Documentation Preview / Deploy Preview failed in "Install dependencies" (`git clone https://github.com/squidfunk/mike.git` failed; it passed on `a682a767f`); re-run of the failed job: success. Test querymt-gpui / Tests and Test qmacp and qmcp / Tests hung in their test step for more than 100 minutes (both passed on `a682a767f`); runs cancelled and the failed jobs re-run: both success (8 and 6 minutes).
- Linux-only paths (`zbus-secret-service`, `systemd-credentials`): the Linux jobs of Test Agent (Clippy, Standalone upper and lower, Tests) build them; no failure there, so no fix is listed.

## `dev` moved after 7.1; landing (task 8.7)

`git fetch origin` after 8.6: `origin/dev` `4fdf3a839` (#1403, `fix(gpui): find dx on PATH in hot-patch.sh`, with its knowledge note and evidence): `crates/querymt-gpui/scripts/hot-patch.sh`, `crates/querymt-gpui/knowledge/development.md`, `.qmt/knowledge/evidence/crates/querymt-gpui/knowledge/development.md.json`; no runtime-side path, no `.rs` or `Cargo.*` file. Merged with `tools/gm merge --no-ff -X find-renames=30 origin/dev`: merge `c4ee4fcba`, no conflict, the remerge diff is empty, the three files equal `dev`'s; `git merge-base --is-ancestor origin/dev HEAD` succeeds.

8.1 repeated on the new head: the name list (7059) is identical to the one of 8.1 (so the same 11 allowed names are missing); the typeshare `diff` against `oracle/dev-types.ts` is empty; the fixtures differ from `ab69d353f` as in 8.1. The oracles were not re-taken: `dev`'s new commits change no Rust source, so its names and types are those of `4767bd2ef`. Aliases of the package the commits touch: `cargo t-gpui --no-fail-fast` 1836 passed, `cargo cl-gpui` no warning; `bash -n hot-patch.sh` ok. Knowledge check (local): the same 29 findings.

PR #1400 marked ready after this push. Merge with `gh pr merge 1400 --merge`: on the user's go (pending).
