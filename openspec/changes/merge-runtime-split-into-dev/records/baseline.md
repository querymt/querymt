# Baseline

## Setup (task 1.1)

- Freeze of the runtime-side paths on `dev` confirmed announced by the user on 2026-12-18.
- `git fetch origin`; `git rev-parse origin/dev` = `4767bd2ef` (`chore(llama-cpp): update llama.cpp to b13435 (#1398)`).
- Integration checkout: worktree `/Users/wiking/qmt/querymt-merge` on `refact/agent-runtime-ext` at `337d267b3` (the branch head `ab69d353f` plus the commit that adds this change). The main checkout `/Users/wiking/qmt/querymt` was moved to `dev` (fast-forwarded to `4767bd2ef`) so that the branch could be checked out here (user's choice).
- `git status --short` in the checkout: empty.
- Tools: git 2.54.0, mergiraf 0.20.0, cargo-nextest 0.9.136, cargo-hakari 0.9.39, typeshare 1.13.4, ast-grep 0.51.4, rust-analyzer 1.100.1 (all from `~/.cargo/bin`).

## Wrapper check (task 1.2)

- `tools/gm config --get merge.conflictStyle` prints `zdiff3`; `git config --get merge.conflictStyle` prints nothing.
- `tools/gm merge-tree --write-tree --name-only -X find-renames=30 origin/dev HEAD` (`origin/dev` = `4767bd2ef`, `HEAD` = `337d267b3`):
  - with the mergiraf driver: **26** conflicted files;
  - without it (`GM_NO_MERGIRAF=1`, which drops the two mergiraf settings and `core.attributesFile`): **32**.
- Merged clean only with mergiraf (7): `crates/agent-acp/src/stdio.rs`, `crates/agent-kernel/src/agent/{agent_config.rs,execution/stage.rs,execution_tests.rs,handle/utils.rs}`, `crates/agent-kernel/src/middleware/middleware_driver.rs`, `crates/agent-kernel/src/session/mod.rs`. Matches design D2.
- Conflicted only with mergiraf (1): `crates/agent-services/src/tools/context_impl.rs`, which plain git merges clean. It is the `ToolContext` implementation (design D7, stage 5) and is resolved by hand there; if mergiraf's conflict there is noise, that stage uses `mergiraf solve` or the D2 fallback for this file.

## Name list at the branch head (task 1.3)

- `tools/nextest-names.sh` at `337d267b3` (code identical to `ab69d353f`): 19 aliases (`t-agent` ... `t-config`, `t-gpui` skipped), exit 0, **6957** lines, equal to the 6957 of task 10.5 of the split change (19-alias set). 8 m 49 s, first build of this worktree (sccache on).
- Saved as `records/branch-head-nextest-names.txt`.
