# Selection: old against new

Old: `scripts/ci-agent-affected.sh` as saved in `records/old-selection.txt`. New: `scripts/ci-changes.py plan` for the changed path named in each case, on the event of the case (`pull_request`, except the two last). Package names are shortened (`kernel` is `querymt-agent-kernel`, `agent` is `querymt-agent`).

No case selects fewer packages than the old script without a reason from the graph: the rows with packages only in the old set are F_CORE (graph), F_SQLITE (graph, design D2) and F_CORPUS (design D2, D4).

## The 25 cases

| Case | Changed path | Old | New | Only old | Only new | Why |
|---|---|---|---|---|---|---|
| pull_request F_SHARED | `crates/querymt/src/lib.rs` | 19 | 21 | none | session-core, recipes | Two new packages, `querymt-agent-session-core` and `querymt-recipes`, are in the agent area (task 2.2); `querymt-recipes` depends on `querymt` directly and `querymt-agent-session-core` through the protocol types. |
| pull_request F_PROTOCOL | `crates/agent-protocol-types/src/lib.rs` | 19 | 20 | none | session-core | `querymt-agent-session-core` is new and depends on the protocol types. `querymt-recipes` does not, so it is not selected. |
| pull_request F_CORE | `crates/agent-core/src/lib.rs` | 19 | 18 | protocol-types | none | Narrower, by the graph: `querymt-agent-protocol-types` is below `querymt-agent-core` (core depends on it), so a core change cannot reach it. The old script marked the protocol types for every core change ("core re-exports it"). |
| pull_request F_INDEX | `crates/agent-index/src/lib.rs` | 16 | 16 | none | none | Same set. |
| pull_request F_KNOWLEDGE | `crates/agent-knowledge/src/lib.rs` | 15 | 15 | none | none | Same set. |
| pull_request F_SQLITE | `crates/agent-sqlite/src/lib.rs` | 15 | 14 | config | none | Narrower, by the graph (design D2 narrowing 4): `querymt-agent-config` does not depend on `querymt-agent-sqlite` (the old script marked it "via services"; services has sqlite as a dev-dependency only, and dev edges are not followed further). |
| pull_request F_SERVICES | `crates/agent-services/src/lib.rs` | 14 | 14 | none | none | Same set. |
| pull_request F_CONFIG | `crates/agent-config/src/lib.rs` | 13 | 13 | none | none | Same set. |
| pull_request F_KERNEL | `crates/agent-kernel/src/lib.rs` | 12 | 12 | none | none | Same set. |
| pull_request F_MESH | `crates/agent-mesh/src/lib.rs` | 2 | 2 | none | none | Same set. |
| pull_request F_SCHEDULER | `crates/agent-scheduler/src/lib.rs` | 2 | 2 | none | none | Same set. |
| pull_request F_HOOKS | `crates/agent-hooks/src/lib.rs` | 2 | 2 | none | none | Same set. |
| pull_request F_WORKTREE | `crates/agent-worktree/src/lib.rs` | 3 | 3 | none | none | Same set. |
| pull_request F_DELEGATION | `crates/agent-delegation/src/lib.rs` | 2 | 12 | none | acp, dotagents, hooks, kernel, mesh, middleware, providers, scheduler, skills, worktree | Wider, by 2.3: the kernel's `dispatch_coverage_tests.rs` reads `crates/agent-delegation/src` and `/summarizer.rs` (`reads` entry `crates/agent-delegation/src/**`), so a delegation change selects the kernel and every package above it. |
| pull_request F_ACP | `crates/agent-acp/src/lib.rs` | 2 | 2 | none | none | Same set. |
| pull_request F_MIDDLEWARE | `crates/agent-middleware/src/lib.rs` | 3 | 3 | none | none | Same set. |
| pull_request F_SKILLS | `crates/agent-skills/src/lib.rs` | 3 | 3 | none | none | Same set. |
| pull_request F_DOTAGENTS | `crates/agent-dotagents/src/lib.rs` | 2 | 2 | none | none | Same set. |
| pull_request F_PROVIDERS | `crates/agent-providers/src/lib.rs` | 3 | 3 | none | none | Same set. |
| pull_request F_AGENT | `crates/agent/Cargo.toml` | 1 | 1 | none | none | Same set. |
| pull_request F_AGENT_READ | `crates/agent/examples/confs/single_coder.toml` | 4 | 13 | none | acp, delegation, dotagents, mesh, middleware, providers, scheduler, skills, worktree | Wider, by 2.3: `crates/agent/examples/**` is read by `querymt-agent-config`, `querymt-agent-middleware` and `qmt-anthropic`, and `crates/agent/src/**` by the kernel, so the kernel and everything above it come with the config/middleware readers. `querymt-agent-hooks` was marked by the old filter and has no reader (records/reads.md): it is selected here only because it depends on the kernel. |
| pull_request F_CORPUS | `.qmt/knowledge.toml` | 1 | 0 | agent | none | Narrower on purpose (design D2 narrowing 4, D4): the corpus no longer selects `querymt-agent`; the `knowledge` area runs the check. |
| pull_request F_DOCS | `docs/docs/agent/configuration.md` | 7 | 14 | none | acp, hooks, mesh, middleware, providers, scheduler, worktree | Wider, by 2.3: `docs/docs/agent/**` is read by config, delegation, middleware and services; the kernel, skills and dotagents were marked by the old filter and have no reader, and are selected here only through the graph above config and delegation. |
| push F_KERNEL | `crates/agent-kernel/src/lib.rs` | 19 | 12 | none | none | Changed on 2026-12-20 by the user's decision: a push no longer widens the agent area, so it selects what a pull request selects (the 12 of F_KERNEL). The row of the first version of this record read 21 ("push widening is kept"). Coverage of the other packages is carried forward by `codecov.yml`. |
| workflow_dispatch (no input) | `-` | 19 | 21 | none | session-core, recipes | Everything: the two new packages are added. |

## `F_SHARED`, once per path of the old `shared` filter (12 paths)

The new selection is the agent area's packages on `pull_request`. "Old" is all 19 packages for every path (a `shared` hit marks everything).

| Old shared path | Changed path used | New (count) | Not selected now | Added | Why |
|---|---|---|---|---|---|
| `crates/querymt/**` | `crates/querymt/src/lib.rs` | 21 | none | session-core, recipes | Everything depends on `querymt`; two new packages added. |
| `crates/providers/openai/**` | `crates/providers/openai/src/lib.rs` | 2 | agent, acp, config, delegation, dotagents, hooks, index, kernel, knowledge, mesh, middleware, protocol-types, providers, scheduler, skills, sqlite, worktree | none | Narrower on purpose (design D2 narrowing 2): only the packages with a dependency on `qmt-openai`, dev edges included, are selected: `querymt-agent-core` and `querymt-agent-services`. `qmt-openai` is not a dependency of any other agent package, and `querymt-remote` (the third, outside the agent area) is in the `remote` area. |
| `crates/workspace-hack/**` | `crates/workspace-hack/Cargo.toml` | 19 | protocol-types | recipes | Narrower on purpose (narrowing 3): `querymt-agent-protocol-types` does not depend on the workspace-hack. `querymt-recipes` does, and is new. |
| `.config/**` | `.config/nextest.toml` | 21 | none | session-core, recipes | `shared`: everything, two new packages. |
| `.cargo/**` | `.cargo/config.toml` | 21 | none | session-core, recipes | `shared`: everything, two new packages. |
| `rust-toolchain.toml` | `rust-toolchain.toml` | 21 | none | session-core, recipes | `shared`: everything, two new packages. |
| `Cargo.toml` | `Cargo.toml` | 21 | none | session-core, recipes | `shared`: everything, two new packages. |
| `Cargo.lock` | `Cargo.lock` | 21 | none | session-core, recipes | `shared`: everything, two new packages. |
| `.github/workflows/test-agent.yml` | `.github/workflows/test-agent.yml` | 21 | none | session-core, recipes | An extra path of the agent area: all its packages, two new. |
| `.github/actions/rust-setup/**` | `.github/actions/rust-setup/action.yml` | 21 | none | session-core, recipes | `shared`: everything, two new packages. |
| `scripts/ci-agent-affected.sh` | `scripts/ci-agent-affected.sh` | 0 | agent, acp, config, core, delegation, dotagents, hooks, index, kernel, knowledge, mesh, middleware, protocol-types, providers, scheduler, services, skills, sqlite, worktree | none | The script is deleted in task 7.2, in the same commit that adds `ci.yml`; nothing selects on a path that no longer exists. Its replacement, `scripts/ci-changes.py`, is in `shared`. |
| `scripts/split-codecov.py` | `scripts/split-codecov.py` | 21 | none | session-core, recipes | An extra path of the agent area: all its packages, two new. |

## Reading the result

- Narrower, each by the graph or by design D2: F_CORE (protocol types), F_SQLITE (config), F_CORPUS (root), `crates/providers/openai/**`, `crates/workspace-hack/**`.
- Wider, each by a read found in 2.3: F_DELEGATION, F_AGENT_READ, F_DOCS.
- New packages: `querymt-agent-session-core` and `querymt-recipes` appear wherever the graph reaches them (F_SHARED, F_PROTOCOL, push, dispatch).
- The feature of `t-protocol` (`querymt-agent-protocol-types/test-support`) and of `t-session-core` (`querymt-agent-session-core/test-support`) is added to the `features` output, which the old script did not do; `scripts/ci-changes.py agent-plan` prints it (test `test_agent_plan_without_a_list_resolves_all_21_with_alias_features`).
- The old script marked `hooks` for F_AGENT_READ and `kernel`, `skills`, `dotagents`, `agent` for F_DOCS without a reader (records/reads.md); the new one selects those packages only where the graph reaches them.

## Replay of the last 40 pushes to `dev`, after the two changes of 2026-12-20

Command: for each of the first-parent commits `git log --first-parent -40 origin/dev` (`935804c72` back to `2c7fc7676`), the files of `git diff --name-only <sha>^1 <sha>` through `plan(files, "push", ...)` of the committed script (before: push widening, a note counts as code) and of the working copy (after). Graph and areas as at this branch.

| | Before | After |
|---|---|---|
| Agent packages run, summed over the 40 pushes | 504 | 465 |
| Pushes that select the agent area | 24 | 23 |
| Pushes that select all 21 packages | 24 | 20 |

Why the 20 pushes still select all 21: `Cargo.lock` 14, the graph 3 (the changed package is low in it), `.cargo/config.toml` 2, `.config/nextest.toml` 1. The `Cargo.lock` case is the follow-up (design D2, "Not done"): diffing the lock against the base to see which packages changed. Push `07f499b47` (`chore(kb): update docs and evidence`: notes and evidence files only) went from all 21 packages to none; it still selects `knowledge`.
