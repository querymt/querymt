# Design

## Context

See proposal.md for the motivation. The facts below were measured on 2026-12-18 with `git merge-tree --write-tree` (no working tree, index or ref was touched) at branch head `ab69d353f` against `dev` at `9e7803379`. The remote `dev` is one commit further (`4767bd2ef`, llama.cpp b13435, no runtime file).

**Where `dev`'s runtime work arrives.** On the first-parent line of `dev` (63 steps since the fork `cdf36c9d1`), runtime-side packages change in five steps of substance:

| Step | Commit | Runtime-side content |
|---|---|---|
| 12 | `632b975b0` (#1342) | provider account read bound (`a8c58622e`), acceptance approval prompt (`692250079`), failed-prompt card payload |
| 24, 29 | `b1ecaca76` (#1370), `d0af88356` (rmcp 3.15.0) | steering until a run really completes, a steer that arrives as a run finishes, pending inputs in queue order, `discardQueuedInput` withdraws a pending steer |
| 39 | `535779636` (#1379) | open a mesh session this node has not attached yet |
| 43 | `2b43608a4` (#1381) | fix of #1362: `session/summary_fit.rs`, `session/context_budget.rs`, compaction, `ContextPolicy` |
| 54 | `e1fda2e0b` (#1393) | question tool asks all questions in one form; `ToolContext::ask_question` becomes `ask_questions` |

**What a plain merge gives** (default rename threshold, `merge.renameLimit=20000`): 33 conflicted files. 23 are content conflicts (about 2,000 conflicted lines, `CHANGELOG.md` 667 of them), 8 are modify/delete (5 Rust files under `crates/agent-runtime`, 3 knowledge evidence files), 2 are file-location conflicts for the two new session files. The hunks overstate the work: `crates/agent-worktree/src/lib.rs` is one hunk of 403 lines for a +6/-4 edit on `dev`.

**What merges without a conflict and is wrong:**
- `cfg(feature = "remote")` comes back into the kernel, which has no such feature. One case has no conflict at all: the test `a_peer_cannot_withdraw_the_owners_steer` in `crates/agent-kernel/src/agent/session_actor.rs` would never be compiled.
- `ToolContext` (`crates/agent-services/src/tools/tool_context.rs`) is changed by both sides without a conflict: `dev` renames `ask_question`, the branch removes `as_any`, `workspace_service` and `owner_host` and adds `extensions()`. Every implementation in the new packages has to follow.
- `dev` adds `steering_discard` to `crates/agent-runtime/src/control/capabilities.rs`, a file the branch deleted; the type now lives in `crates/agent-protocol-types/src/capabilities.rs` `ControlFeatureInfo`.
- #1379 puts `listed_session_owners` on `LocalAgentHandle` under `cfg(feature = "remote")` and writes it from `crates/agent-runtime/src/api/sessions.rs`. On the branch the listing loop is `crates/agent-mesh/src/session_listing.rs`, and the kernel may not name the mesh.

**Constraints:**
- The kernel check `scripts/check-agent-kernel.py` runs in CI and fails on a line count above `production_lines` (48259, equal to the measured size), on a changed public-item list, and on any reference to the mesh or ACP package.
- No CI run exists for the branch. `test-agent.yml` and `lint.yml` have `workflow_dispatch` on the branch, on `dev` and on `main`, so a run does not need a mergeable PR.
- The repository has 38 worktrees that share one git configuration and one `rr-cache`.

## Goals / Non-Goals

**Goals:**
- Every `dev` change to a runtime-side file is in the merged head, in the package the split assigns it to, and its tests run.
- Each staged merge is one commit that builds and passes the checks of its stage, so a later failure can be bisected to a stage.
- The silent mis-merges are found by a command, not by reading.
- No git setting of the merge reaches another worktree.

**Non-Goals:**
- A smaller diff for PR #1400. It stays a merge of about 190k added lines; review rests on the split change's records and on the stage records of this change.
- Making `mergiraf` a permanent merge driver of the repository.

## Decisions

### D1. Merge `dev` into the branch, in six stages

`dev` is merged into `refact/agent-runtime-ext` at six points of its first-parent line. The last point is the `dev` tip at that time.

| Stage | Merge point | Brings |
|---|---|---|
| 1 | `632b975b0` | #1342 |
| 2 | `d0af88356` | #1370, rmcp 3.15.0, the CI switch to `dev` |
| 3 | `535779636` | #1379 |
| 4 | `2b43608a4` | #1381 |
| 5 | `e1fda2e0b` | #1393 |
| 6 | `dev` tip (at least `4767bd2ef`) | demos test, version, llama.cpp b13435 |

```mermaid
flowchart TD
    A[merge next point, no commit] --> B[resolve by the rules of D3]
    B --> C[place dev's edits of deleted files by hand]
    C --> D{stage gates of D5 pass?}
    D -- no --> B
    D -- yes --> E[commit the merge, write the stage record]
    E --> F{last stage?}
    F -- no --> A
    F -- yes --> G[final gates of D9, push, CI, land PR 1400]
```

*Alternatives.* One merge of the `dev` tip: five unrelated features in one resolution, no bisect, and the #1379 rework blocks everything else. Rebasing the branch onto `dev`: 146 commits replayed across renames, each of which can conflict, and every commit hash the split's records cite changes. Cherry-picking `dev`'s runtime commits onto the branch: the gpui and provider commits between them depend on them, and the result is not a merge of `dev`.

### D2. Git settings per command, through a wrapper in this change

All merge commands go through `openspec/changes/merge-runtime-split-into-dev/tools/gm`, a shell script that runs `git` with these settings as `-c` options and writes no configuration:

| Setting | Why |
|---|---|
| `rerere.enabled=true`, `rerere.autoUpdate=false` | A stage that is aborted and redone, and a late re-merge of a moved `dev` tip, reuse the recorded resolutions. The result is still staged by hand. |
| `merge.conflictStyle=zdiff3` | Each conflict shows the fork-point text, so the small edit of `dev` is visible inside a large hunk of moved code. |
| `merge.renameLimit=20000`, `diff.renameLimit=20000` | The branch renamed more files than the default limit follows. |
| `merge.mergiraf.driver`, `merge.mergiraf.name`, `core.attributesFile=<this change>/tools/mergiraf.gitattributes` (`*.rs merge=mergiraf`) | Syntax-aware merge of Rust files. |

Each merge passes `-X find-renames=30`.

*Measured.* With the threshold at 30% instead of the default 50%, `crates/agent-kernel/src/agent/execution_tests.rs` and `agent/handle/mod.rs` become content conflicts in the right file instead of modify/delete, and `middleware/mod.rs` merges; no other path of the merged tree differs between the two runs. `mergiraf merge` (0.20.0) on the three revisions of the 19 conflicted Rust files: 7 merge with no conflict left (`agent_config.rs`, `execution/stage.rs`, `handle/utils.rs`, `middleware_driver.rs`, `session/mod.rs`, `execution_tests.rs`, `agent-acp/src/stdio.rs`), 3 have fewer conflicts (`history_consistency_tests.rs` 6 to 3, `agent-mesh/src/handle/remote_connect.rs` 4 to 2, `agent-middleware/src/context.rs` 3 to 1), 9 are no better (`tool_calls.rs`, `handle/core.rs`, `send_agent_lifecycle.rs`, `handle/mod.rs`, `remote_sessions.rs`, `node_manager.rs`, `agent-skills/src/tool.rs`, `agent-worktree/src/lib.rs`, `agent/src/profile_methods.rs`). These figures are for a merge of the `dev` tip; a stage sees a part of them.

A file that `mergiraf` merges clean is not thereby right: `handle/utils.rs` merges clean and carries a `cfg(feature = "remote")` item of `dev`. D3 and D5 cover that.

*Fallback.* If the driver fails on a file (a parse error, a timeout), that stage is merged without the two `mergiraf` settings and `mergiraf solve <file>` is tried per conflicted file.

*Alternatives.* `git config` in the repository: it would change conflict markers and turn on `rerere` in the other 37 worktrees. A separate clone: isolated, but it needs its own build cache and its own remote setup; the wrapper gives the same isolation for the settings. The `rr-cache` directory is still shared; `rerere` only replays a resolution for an identical conflict and never stages it.

### D3. Resolution rules

1. **Structure from the branch, behaviour from `dev`.** Where the branch moved or restructured code, the branch side is taken and `dev`'s edit is applied to it. The edit is read from `git diff <previous point> <point> -- <old path>`, not from the conflict hunk.
2. **The work list of a stage** is `git diff --stat <previous point> <point>` over `crates/agent-runtime`, `crates/agent`, `crates/agent-services`, `crates/agent-core`, `crates/agent-protocol-types`, `crates/agent-session-core` and `crates/querymt-remote`. Each file on it ends in one of three states, written in the stage record: merged and read (`git diff HEAD -- <file>` before the commit), resolved by hand, or placed by hand in a named file. A file that merged without a conflict is read like the others.
3. **No `cfg(feature = "remote")` in the kernel.** Code `dev` put under it moves to `querymt-agent-mesh`. Code under `cfg(not(feature = "remote"))` becomes the kernel's path for "no `EndpointResolver` is provided" (`self.ports().endpoint_resolver()` is `None`), with `dev`'s error texts.
4. **Tests follow their code.** A test that needs the kernel only loses its `cfg`; a test that needs the mesh goes to the mesh package (`crates/agent-mesh/src/session_actor_mesh_tests.rs` for session-actor cases); a test that needs two feature packages goes to `crates/agent/tests/it`. No test is deleted; a renamed test is listed in the stage record with both names.
5. **New files of `dev`** under `crates/agent-runtime/src/session/` go to `crates/agent-kernel/src/session/`, and onto the kernel file list of `scripts/check-agent-kernel.py` (`KERNEL_INCLUDE`) when no directory entry covers them. `summary_fit.rs` has a `#[cfg(test)] use` among its imports; if `--measure-file session/summary_fit.rs` stops counting there, the import moves into the test module so the file is counted in full.
6. **A new `pub` on a kernel item** names its calling package in the commit message (the rule of the split change, task 10.3), and `#![warn(unreachable_pub)]` stays clean.
7. **Files a merge leaves under `crates/agent-runtime`** are deleted in the same merge, after their `dev` edit is placed: `api/sessions.rs` and `control/capabilities.rs` in every case, and `agent/execution_tests.rs`, `agent/handle/mod.rs`, `middleware/mod.rs` if the lower rename threshold does not pair them in that stage.
8. **A merge commit holds everything its stage needs to pass D5**, the hand-placed code included. `git show --remerge-diff <merge>` then shows exactly what was done by hand, and that output is what a reviewer of a stage reads.

*Alternative to 8.* Commit the textual merge first and fix it in following commits: smaller commits, but the merge commit does not build, so bisect lands on it for every later failure.

### D4. The `dev` tip is the oracle

The branch claims no behaviour change outside its listed breaking changes, so outputs of `dev` can be compared with the merged head. Three records are taken in a detached checkout of the `dev` tip and committed under `oracle/` of this change:

| Record | How | Check on the merged head |
|---|---|---|
| `dev-nextest-names.txt` | `tools/nextest-names.sh`: for every `t-*` alias of `.cargo/config.toml` except `t-gpui`, the alias's arguments with `nextest list ... --message-format oneline`; the last `::` segment of each line; sorted, duplicates kept | The names of `dev` that are missing on the merged head are a subset of `oracle/allowed-missing.txt` (the 11 names the split change allows, task 10.5) plus the renames a stage record lists. This finds a test lost in a deleted file and a test that is compiled out. |
| `dev-types.ts` | `scripts/generate-types.sh`, the file `target/generated/types.ts` | `diff` with the merged head's output is empty. |
| `dev-capabilities.diff` | `git diff cdf36c9d1 <dev tip> -- crates/agent-runtime/src/control/capabilities.rs` | The twelve fixtures under `crates/agent-kernel/tests/fixtures/capabilities/`, regenerated, differ from before by what this diff adds and nothing else. Today that is the key `steering_discard` under `features`. |

The script runs unchanged on both sides because it reads the aliases of the checkout it runs in (`t-runtime` on `dev`, the 19 agent aliases on the merged head).

*Alternative.* Comparing against the fork-point baseline of the split change (`baseline/nextest-names.txt`, `baseline/typeshare/`): it does not contain what `dev` added, which is exactly what has to be shown present.

### D5. Stage gates

A stage is committed when all of these pass. "Affected packages" are the packages that hold a file of the stage's work list.

1. No conflict marker: `rg -n '^(<<<<<<<|\|\|\|\|\|\|\||>>>>>>>)( |$)' --glob '!openspec/**' --glob '!*.md'` prints nothing, and `git ls-files crates/agent-runtime` prints nothing.
2. No mesh cfg in the kernel: `rg -n 'feature\s*=\s*"remote"' crates/agent-kernel/src` prints nothing.
3. One compile pass over the composition: `cargo check -p querymt-agent --all-targets --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote --keep-going` has no error.
4. Per affected package, in dependency order (services, kernel, feature packages, root): the focused tests of the stage with `cargo t-<alias> -E '<filter>'`, then `cargo fmt -p <package> -- --check`, then `cargo cl-<alias>`. The `cl-` aliases use `-D warnings`, so `unexpected_cfgs` (a `feature` value the package does not declare) and `unreachable_pub` are errors.
5. `python3 scripts/check-agent-kernel.py` passes, with `scripts/agent-kernel-public-api.txt` and `scripts/agent-kernel-test-support.txt` regenerated by `--write-api` in the same commit and their diff read. `production_lines` is set to the measured size of that stage (D8).
6. `cargo t-agent --no-run` builds, and the full `cargo t-<alias>` of each affected package passes.
7. `cargo hakari verify` passes.

On macOS the `zbus-secret-service` and `systemd-credentials` paths are compiled out; the stage record says so. CI on Linux covers them.

### D6. #1379 on the split: the mesh owns the hint and the discovery

Today on the branch the kernel opens a session of another node only when a bookmark exists: `crates/agent-kernel/src/agent/handle/core.rs` calls `EndpointResolver::load_remote_session(runtime, session_id, bookmark, window)` and `send_agent_lifecycle.rs` calls `resume_remote_session(runtime, session_id, bookmark)`; without a bookmark both answer `Session has no profile binding`. `dev` adds two sources for an owner (a hint from a live listing, then scoped actor discovery) and four error cases.

The placement:

- **The hint cache** is a field of `RemoteState` (`crates/agent-mesh/src/attachments.rs`), next to `node_cache`, with `dev`'s type (`moka::sync::Cache<String, ListedSessionOwner>`; `moka` is already a dependency of the mesh package) and `dev`'s bounds.
- **The hint is written** in `crates/agent-mesh/src/session_listing.rs`, in the loop that builds `bookmark_owners`, under `dev`'s condition (a live entry of a session that has no bookmark).
- **The order of the decision stays in the kernel** and names no mesh type: local store, local actor in the registry, local profile binding, bookmark; a session that is local and bookmarked is a conflict. Only then is the port asked.
- **The port gains the owner question.** `EndpointResolver` (`crates/agent-kernel/src/extension/endpoint_resolver.rs`) gets one member that answers, for a session that is neither local nor bookmarked, the node that owns it or a typed "unknown", "lookup failed or timed out", "owner unreachable" or "access denied". `load_remote_session` and `resume_remote_session` take the owner as either a bookmark or a discovered node id, the kernel's form of `dev`'s `RemoteOpenOwner`. The first attach of a discovered owner goes through the existing open connect path of the mesh, which saves the bookmark.
- **Without a provider** the kernel answers with `dev`'s texts for a build without the mesh: `Session is owned by a peer, but this build does not support mesh sessions` for a bookmarked session, `Session not found locally` otherwise.
- **`delegateModels` and `setDelegateModel`** (`dev`'s `ensure_delegate_session_owned` in `node_manager.rs` and `delegate_owner_call_error`) are mesh code and merge into `crates/agent-mesh/src/node_manager.rs` and `handle/remote_sessions.rs`; the two `cfg(not(feature = "remote"))` arms `dev` added to `ext_profiles.rs` become the no-provider arms of `crates/agent/src/profile_methods.rs`.

```mermaid
sequenceDiagram
    participant C as Client
    participant K as Kernel (AgentRuntime)
    participant P as EndpointResolver (mesh)
    participant O as Owner node
    C->>K: session/load (id)
    K->>K: local store, local actor, profile binding, bookmark
    alt local
        K-->>C: local load
    else bookmarked
        K->>P: load_remote_session(bookmark)
    else unknown here
        K->>P: owner of id?
        P->>P: listed-owner hint, else scoped discovery
        alt owner found
            P-->>K: node id
            K->>P: load_remote_session(discovered node)
            P->>O: open connect (access checked)
            O-->>P: session state
            P->>P: save bookmark
            P-->>K: LoadSessionResponse
            K-->>C: response
        else unknown, timeout, unreachable or denied
            P-->>K: typed error
            K-->>C: the matching error with the session id
        end
    end
```

The acceptance tests are `dev`'s: `first_load_and_resume_discover_the_listed_owner`, `first_load_reports_an_unreachable_listed_owner_without_bookmarking_it`, `first_load_distinguishes_lookup_timeout_from_an_unknown_id`, `local_session_wins_over_a_listed_owner_but_not_over_a_bookmark` (in `remote_connect.rs`, now `crates/agent-mesh/src/handle/remote_connect.rs`) and the cases `dev` added to `crates/agent/src/runtime_tests/handle/remote_ext.rs`, which merge without a conflict. `scripts/arch-boundary.py --expect-zero` over fresh SCIP indexes shows that no kernel-to-mesh reference and no new feature-to-feature edge came in.

*Alternatives.* Keep the cache on the kernel's handle: the kernel check counts it as a mesh reference only if it names a mesh type, but it is mesh state in the kernel, which the split removed in group 4. A second port for discovery: `EndpointResolver` is already the single port for "sessions other than local ones" (its doc comment, design D9 of the split), and a second one would split one decision across two providers.

The exact member names and error type are settled when stage 3 is built; the placement above is fixed.

### D7. Capability flag, `ToolContext`, steering test

- `steering_discard` becomes a field of `ControlFeatureInfo` in `crates/agent-protocol-types/src/capabilities.rs`, with `dev`'s doc comment and `#[serde(default)]`, and is set by the contributor that sets `steering` (the report is assembled in `crates/agent-kernel/src/extension/report.rs`). `dev`'s assertion on `wire["features"]["steering_discard"]` moves to the test that asserts `session_mcp_replace` today. The twelve fixtures are regenerated with the two ignored generators: `capabilities_baseline_tests::generate_*` in the kernel (build `c`) and the generators of `crates/agent-mesh/src/capabilities_mesh_tests.rs` (builds `a` and `b`).
- `ToolContext` keeps both sides' members. Its implementations are found with `ast-grep run -l rust -p 'impl ToolContext for $T { $$$ }' crates` and by the compile pass of D5.
- `a_peer_cannot_withdraw_the_owners_steer` follows rule 4 of D3: if it builds with the kernel's `TurnPrincipal` alone, the `cfg` is removed; otherwise it moves to `crates/agent-mesh/src/session_actor_mesh_tests.rs`. Either way its name is in the merged name list.

### D8. Lock file, workspace hack, version, changelog, kernel allowance, knowledge notes

- **`Cargo.lock`**: at every stage `dev`'s side is taken, then cargo adds the branch's packages (`cargo metadata --format-version 1 > /dev/null`). This keeps `dev`'s dependency updates (rmcp 3.15.0, rusqlite 0.44). The lock is never merged by hand.
- **`crates/workspace-hack/Cargo.toml`**: regenerated with `cargo hakari generate`; `cargo hakari verify` is a stage gate.
- **Version**: stage 6 sets `[workspace.package] version` to `2.0.0` and runs `scripts/sync_python_package_versions.py`. `dev` keeps the version of the next release in `Cargo.toml` (`9e7803379` set 1.2.0 after the tag `v1.1.0`), so the bump belongs to the merge.
- **`CHANGELOG.md`**: `dev`'s file is taken whole, and one "Unreleased" section is put above `1.1.0` with the entries the branch added since the fork (`git diff cdf36c9d1 ab69d353f -- CHANGELOG.md`, added lines only), in the branch's headings. An entry the branch added that `dev` already released is dropped from "Unreleased".
- **Kernel allowance**: `production_lines` of `scripts/agent-kernel-allowance.json` follows the measured size at each stage that adds kernel lines. One entry in `openspec/changes/split-runtime-into-kernel-and-extensions/deviations.md` (the next free number after DEV-252) quotes the user's decision, and lists per stage the old figure, the new figure and the three files that grew most. `test_support_items` may rise only by items `dev`'s tests need, each named in that entry.
- **Knowledge notes**: `dev`'s edits to `crates/agent-runtime/knowledge/{README,execution,delegation}.md` are applied to the moved notes with the new paths in their `knowledge_paths`, `knowledge_sources` and `Source:` lines. The three evidence files under `.qmt/knowledge/evidence/crates/agent-runtime/` stay deleted; evidence for the moved notes is the re-acknowledgement step of the split change, which follows this change.

### D9. Final gates, CI and landing

After stage 6, on one head:

- the three oracle checks of D4;
- all 19 agent aliases `cargo t-<alias>` and `cargo cl-<alias>`, and `cargo t-gpui`, `cargo cl-gpui`;
- `python3 scripts/check-agent-kernel.py`, `python3 scripts/count-test-support.py`, and `scripts/arch-boundary.py` with the `--expect-zero` edges the split change uses, over fresh SCIP indexes;
- the special builds: `cargo build -p qmt-openai --release --target wasm32-wasip1`, `cargo check -p querymt-agent-py` (with `PYO3_PYTHON`), `cargo check -p querymt-mobile-ffi`, `cargo check -p querymt-agent --no-default-features`, `cargo test -p querymt-agent-kernel --doc`, and the named no-mesh test `mesh_section_in_a_build_without_the_mesh_feature`;
- `cargo hakari verify`, `cargo fmt --all -- --check`;
- the page comparison of the `querymt_agent` documentation (task 10.4 of the split) against the `dev` tip instead of the fork point, recorded as counts;
- `openspec validate --strict` for this change and for the split change.

CI: a baseline run of `test-agent.yml` and `lint.yml` is started by `workflow_dispatch` on the branch head before stage 1, so that a failure the branch already has is told apart from one the merge causes. After each pushed stage the same two workflows are dispatched. Once stage 6 is pushed PR #1400 no longer conflicts and the pull-request workflows run.

Landing: PR #1400 is marked ready and merged with a merge commit. If non-frozen paths of `dev` moved after stage 6, `dev` is merged once more through the wrapper first.

## Risks / Trade-offs

- [The #1379 placement needs a port change that the tests of `dev` do not fully pin, for example the order of hint and bookmark on resume] → Stage 3 is its own merge; `dev`'s four connect tests and the `remote_ext.rs` cases are the acceptance; `--remerge-diff` of that merge is reviewed by the user before stage 4 starts.
- [A clean `mergiraf` merge puts `dev` code in a place where it compiles and is wrong] → Rule 2 of D3 reads every merged file of the work list; gates 2, 4 and 5 of D5 catch mesh cfgs, undeclared features, unreachable `pub` and kernel references; the name oracle catches tests that no longer run.
- [The name oracle compares bare names, so a test lost in one package is hidden by a test of the same name in another] → Duplicates are kept, so the count per name must also match; the split change uses the same form (its deviations DEV-178).
- [`rerere` replays a resolution that was wrong the first time] → `rerere.autoUpdate=false`; a replayed file is read again; `git rerere forget <path>` drops a recorded resolution.
- [`dev` gets a runtime-side commit during the freeze] → The stage that follows merges it like the others; the work list of rule 2 shows it. The freeze is a request to people, not a branch rule.
- [The branch fails CI for reasons older than the merge (it has never run)] → The baseline dispatch before stage 1 shows them; they are fixed in commits before stage 1 or recorded as known.
- [Evil merges are hard to review] → `git show --remerge-diff` per stage and a stage record with the three-state list of rule 2.
- [The typeshare output differs from `dev`'s only in declaration order because types moved between packages] → The split's own check against its baseline passes byte for byte at the branch head, so order is stable today; if a stage breaks it, the difference is recorded with a sorted comparison and the user decides.
- [The kernel grows by the lines `dev` added, further from the 25k target] → Accepted by the user; the deviations entry records the figure per stage so the growth is attributable.

## Migration Plan

1. Freeze the runtime-side paths on `dev`; fetch; record the baseline (CI dispatch, kernel check figures, oracles).
2. Stages 1 to 6, each tagged locally `merge-stage-<n>` after its commit and pushed.
3. Final gates; push; CI on PR #1400; fix; merge commit into `dev`; lift the freeze.
4. Nodes on 1.x and nodes on the merged build cannot share sessions (the split's mesh wire break); release notes of 2.0.0 say so. Nothing else is migrated: no configuration key and no database schema changes.

**Rollback.** Before landing nothing has touched `dev`: a stage is undone with `git reset --hard merge-stage-<n-1>` in the integration checkout. After landing, `git revert -m 1 <merge>` on `dev` restores the 1.2.0 line; a later second landing then needs that revert reverted first.

## Open Questions

- Whether `a_peer_cannot_withdraw_the_owners_steer` can stay a kernel test (D7). Either answer is covered by rule 4 of D3.
- Whether a `workflow_dispatch` run of `test-agent.yml` selects every agent package or none: its `detect` job computes the affected set from a base. If it selects none, the baseline is the PR run after stage 6 and local runs until then.
- The exact names of the new `EndpointResolver` member and of the kernel's owner type (D6).
