# Proposal

## Why

`refact/agent-runtime-ext` holds the finished change `split-runtime-into-kernel-and-extensions` (146 commits since the fork at `cdf36c9d1`, all 103 tasks ticked), but it cannot be merged: `dev` is 270 commits ahead, PR #1400 is a conflicting draft, and no CI workflow has ever run on the branch. In those 270 commits, 14 edit `crates/agent-runtime` (45 files, +4692/-417), a package the branch deleted, so a plain merge leaves 33 conflicted files and several changes that merge without a conflict and are wrong. Every further day of runtime work on `dev` adds to that, so the merge is done now, as a planned change with its own checks.

## What Changes

- **`dev` is merged into `refact/agent-runtime-ext` in six staged merges**, one per step in which `dev` changed runtime-side code, and the branch then lands in `dev` through PR #1400 as a merge commit.
- **The runtime work `dev` did since the fork is placed in the packages of the split**, with its behaviour and its tests unchanged:
  - the bounded provider account read and the acceptance approval prompt (#1342);
  - the steering fixes and the withdrawal of a pending steer through `querymt/session/discardQueuedInput`, with the `steering_discard` capability flag (#1370);
  - opening a mesh session that this node has not attached yet (#1379), whose owner hint and owner discovery become state and code of `querymt-agent-mesh`, reached through the kernel's `EndpointResolver` port;
  - the context budget and the summary fit of compaction (#1381, fix of #1362);
  - the question tool asking all its questions in one form (#1393).
- **`dev`'s behaviour is the acceptance test.** Three records are taken from the `dev` tip before the first merge (the test names, the typeshare output, the capability flags) and compared with the merged head.
- **The kernel's own gates are re-run on the merged head**, and the kernel's production-line allowance is raised to the measured size (the user's decision of 2026-12-18), with an entry in the deviations of the split change.
- **The workspace version becomes 2.0.0.** `dev` released 1.0.0 and 1.1.0 since the fork and is at 1.2.0; the branch carries breaking changes, so the next release is a major one (the user's decision of 2026-12-18). The branch's `CHANGELOG.md` entries go under "Unreleased", above the 1.1.0 and 1.0.0 sections of `dev`.
- **Runtime-side paths on `dev` are frozen** from the first merge until PR #1400 lands (the user's decision of 2026-12-18): `crates/agent-runtime`, `crates/agent`, `crates/agent-services`, `crates/agent-core`, `crates/agent-protocol-types`, `crates/querymt-remote`.
- **BREAKING**: none of its own. The breaking changes that reach `dev` with this merge are the ones the proposal of `split-runtime-into-kernel-and-extensions` lists (mesh session wire, `querymt/capabilities` method list, method-not-found for absent features, the recovery methods without a client connection, shutdown order, `querymt_agent_runtime::` and `querymt_agent::` Rust paths, Cargo features of the removed package, log targets). Their `CHANGELOG.md` entries exist on the branch and are kept.
- **Kernel Rust API**: the `EndpointResolver` port changes so that the kernel can ask the mesh for the owner of a session that has no bookmark (design D6). Its implementors are `querymt-agent-mesh` and test fixtures; no `querymt_agent::` path of a consumer changes because of it. `scripts/agent-kernel-public-api.txt` is regenerated.

## Non-goals

- **New behaviour.** Nothing is added that neither side has today. A difference between `dev` and the merged head that is not one of the split's listed breaking changes is a defect of the merge.
- **Rebasing the branch.** Its 146 commits keep their hashes; the records of the split change cite them.
- **Reducing the kernel.** The lines `dev` added to kernel files stay in the kernel. Compaction is a non-goal of the split, and the 25k target was already not met.
- **Re-running the measurements of task 10.1 of the split change** (the user's decision of 2026-12-18: skipped).
- **The follow-ups the split change lists under "Workflow follow-up"**, including the accounting of lost `querymt_agent::` paths against `CHANGELOG.md`. The path comparison is re-run here against the `dev` tip and recorded; sorting it into entries stays a follow-up.
- **Archiving `split-runtime-into-kernel-and-extensions`.** It waits for this change, because its last step (the re-acknowledgement of the knowledge evidence) allows no code change after it.
- **`querymt-gpui` UI work.** `dev`'s desktop changes arrive unchanged; they name `querymt_agent_session_core` only, which the branch does not touch.
- **Rewriting open changes for the new package layout.** `dev` added no mention of the old paths to an open change since the fork (114 hit lines before and after the merge preview).

## Capabilities

### New Capabilities

None.

### Modified Capabilities

None. The change sets `skip_specs: true`: it integrates two lines of work whose behaviour is already specified. The split's requirements are the delta specs of `split-runtime-into-kernel-and-extensions` (`agent-extensions`, `mesh-actor-references`, `remote-session-sync`), and `dev`'s behaviour is what `dev` ships and tests today. `dev` changed none of those three specs since the fork. This change has to keep both and adds no requirement of its own.

## Impact

**Packages and features:**

| Package | Change | Features whose code changes |
|---|---|---|
| `querymt-agent-kernel` | Receives `dev`'s steering, compaction (`session/summary_fit.rs`, `session/context_budget.rs`), elicitation and tool-call changes; the `EndpointResolver` port changes | none (the kernel has no `remote`; `test-support` for moved test helpers) |
| `querymt-agent-mesh` | Receives #1379: the listed-owner hint, owner discovery, the delegate-model owner connect | none |
| `querymt-agent-middleware` | Receives the `ContextPolicy` use of the context middleware (#1381) | none |
| `querymt-agent-acp` | Receives the one-form question flow of the stdio front end (#1393) | none |
| `querymt-agent-skills`, `querymt-agent-worktree`, `querymt-agent-providers`, `querymt-agent-delegation`, `querymt-agent-config` | Receive `dev`'s edits to the files that moved there | `oauth` of providers (the account read) |
| `querymt-agent-protocol-types` | `ControlFeatureInfo` gains `steering_discard` (from `dev`; the branch moved the type here) | none |
| `querymt-agent-services` | `ToolContext` has both sides' changes: `ask_questions` from `dev`, the typed extension map from the branch | `test-support` |
| `querymt-agent` | Receives `dev`'s profile-method and test edits; version 2.0.0 | `remote` |
| `querymt-agent-runtime` | Stays removed; the five files a merge leaves behind are deleted after their `dev` edits are placed | all (removed) |
| `querymt-agent-session-core`, `querymt-agent-core`, `querymt`, `querymt-recipes`, `querymt-cli`, `qmt-*` providers, `querymt-gpui` | Arrive from `dev` unchanged | none |
| `querymt-agent-py`, `querymt-py` | `pyproject.toml` version 2.0.0 | none |
| `querymt-workspace-hack` | Regenerated with `cargo hakari generate` | none |

**Contracts:**
- Typeshare output: equal to the `dev` tip's, byte for byte. `ControlFeatureInfo.steering_discard` and the question-form types are `dev`'s and already in that output.
- `querymt/capabilities`: `features.steering_discard` is reported as on `dev`. The twelve capability fixtures change by that flag only.
- Unchanged by this change: TOML/JSON configuration, hook and middleware behaviour, provider wire shapes, the Extism plugin contract, the session DB schema, Python and mobile binding surfaces.

**Tooling and docs:**
- `Cargo.toml` (version), `Cargo.lock`, `crates/workspace-hack`, `crates/py/*/pyproject.toml`.
- `scripts/agent-kernel-allowance.json`, `scripts/agent-kernel-public-api.txt`, `scripts/agent-kernel-test-support.txt`.
- `crates/agent-kernel/tests/fixtures/capabilities/*.json` (twelve files).
- `CHANGELOG.md`; the knowledge notes `crates/agent-kernel/knowledge/{README,execution}.md`, `crates/agent-delegation/knowledge/delegation.md`, `crates/agent-services/knowledge/sessions.md`; the three evidence files under `.qmt/knowledge/evidence/crates/agent-runtime/` are deleted.
- `openspec/changes/split-runtime-into-kernel-and-extensions/deviations.md`: one entry for the allowance.
- This change directory: `tools/` (the git wrapper and the attributes file of design D2) and `oracle/` (the three records of design D4).
- Tools on the machine that runs the merge: git 2.54, mergiraf 0.20.0, `cargo-nextest`, `cargo-hakari`, `typeshare`, `ast-grep`, `rust-analyzer` (for `scripts/arch-boundary.py`).

**Coordination:**
- PR #1400 gets its first CI run once it no longer conflicts. The records of the split change that say "passes in CI" are local runs.
- Open changes that edit runtime paths rebase over the merged `dev`, as the split's proposal already says.
