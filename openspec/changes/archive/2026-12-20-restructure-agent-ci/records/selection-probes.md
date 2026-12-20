# Selection probes (task 8.5)

`scripts/ci-changes.py plan --event pull_request` on the file lists of four real pull requests (`gh api repos/querymt/querymt/pulls/<n>/files`), run on branch `chore/refactor_ci` at `94cdbf805`. Nothing was pushed for the probes.

## #1405: feat(gpui): quote parts of agent replies (43 files)

```
### CI plan (pull_request)

| Area | Runs | Why |
|---|---|---|
| agent | no | no affected package and no path |
| extended | no | not run on pull requests |
| gpui | yes | affected: querymt-gpui |
| knowledge | yes | knowledge tool or data: .qmt/knowledge/evidence/crates/querymt-gpui/knowledge/README.md.json |
| lint | yes | every run |
| native-abi | no | no affected package and no path |
| nix | no | no affected package and no path |
| providers | no | no affected package and no path |
| python | no | no affected package and no path |
| qmacp | no | no affected package and no path |
| querymt | no | no affected package and no path |
| remote | no | no affected package and no path |
| support | no | no affected package and no path |
```

## #1403: fix(gpui): find dx on PATH in hot-patch.sh (3 files)

```
### CI plan (pull_request)

| Area | Runs | Why |
|---|---|---|
| agent | no | no affected package and no path |
| extended | no | not run on pull requests |
| gpui | yes | affected: querymt-gpui |
| knowledge | yes | knowledge tool or data: .qmt/knowledge/evidence/crates/querymt-gpui/knowledge/development.md.json |
| lint | yes | every run |
| native-abi | no | no affected package and no path |
| nix | no | no affected package and no path |
| providers | no | no affected package and no path |
| python | no | no affected package and no path |
| qmacp | no | no affected package and no path |
| querymt | no | no affected package and no path |
| remote | no | no affected package and no path |
| support | no | no affected package and no path |
```

## #1393: feat: answer multi-question asks in one card with back and forward (34 files)

```
### CI plan (pull_request)

| Area | Runs | Why |
|---|---|---|
| agent | yes | affected: querymt-agent-protocol-types, querymt-agent-core, querymt-agent-index, querymt-agent-knowledge and 16 more |
| extended | no | not run on pull requests |
| gpui | yes | affected: querymt-gpui |
| knowledge | yes | knowledge tool or data: .qmt/knowledge/evidence/crates/agent-runtime/knowledge/README.md.json |
| lint | yes | every run |
| native-abi | no | no affected package and no path |
| nix | no | no affected package and no path |
| providers | no | no affected package and no path |
| python | yes | affected: querymt-agent-py |
| qmacp | no | no affected package and no path |
| querymt | no | no affected package and no path |
| remote | no | no affected package and no path |
| support | no | no affected package and no path |

Agent packages: querymt-agent-protocol-types, querymt-agent-core, querymt-agent-index, querymt-agent-knowledge, querymt-agent-sqlite, querymt-agent-services, querymt-agent-config, querymt-agent-kernel, querymt-agent-acp, querymt-agent-providers, querymt-agent-middleware, querymt-agent-mesh, querymt-agent-scheduler, querymt-agent-hooks, querymt-agent-worktree, querymt-agent-delegation, querymt-agent-skills, querymt-agent-dotagents, querymt-agent, querymt-agent-session-core
```

## #1419: chore: add some common guardrails to the agent crates (214 files)

```
### CI plan (pull_request)

| Area | Runs | Why |
|---|---|---|
| agent | yes | shared input: Cargo.toml |
| extended | no | not run on pull requests |
| gpui | yes | shared input: Cargo.toml |
| knowledge | yes | corpus file: crates/agent-config/src/config/hooks.rs |
| lint | yes | every run |
| native-abi | no | no affected package and no path |
| nix | yes | shared input: Cargo.toml |
| providers | yes | shared input: Cargo.toml |
| python | yes | shared input: Cargo.toml |
| qmacp | yes | shared input: Cargo.toml |
| querymt | yes | shared input: Cargo.toml |
| remote | yes | shared input: Cargo.toml |
| support | yes | shared input: Cargo.toml |

Agent packages: querymt-agent-protocol-types, querymt-agent-core, querymt-agent-index, querymt-agent-knowledge, querymt-agent-sqlite, querymt-agent-services, querymt-agent-config, querymt-agent-kernel, querymt-agent-acp, querymt-agent-providers, querymt-agent-middleware, querymt-agent-mesh, querymt-agent-scheduler, querymt-agent-hooks, querymt-agent-worktree, querymt-agent-delegation, querymt-agent-skills, querymt-agent-dotagents, querymt-agent, querymt-agent-session-core, querymt-recipes
```

## Reading

- **#1405** (gpui only) selects `gpui` and `knowledge` (the corpus names changed gpui files) and not `agent`: no agent package is affected. Same for **#1403** (a gpui script, its note and evidence).
- **#1393** (the question flow, 34 files) touches `querymt-agent`, `querymt-agent-protocol-types` and `querymt-agent-services`; the plan selects those and everything above them, 20 of the 21 agent packages (all but `querymt-recipes`, which depends on none of the three; `querymt-agent-session-core` is above the protocol types and is selected), plus `gpui` and `python` through `querymt-agent` and the protocol types. `git diff 2b43608a4 e1fda2e0b --stat` (the range of the merge, 75 files, which also touches `.github/actions/`, a `shared` path) touches the same three agent packages; its plan selects all 21 because of the `shared` path.
- **#1419** (214 files, 'use clippy flags') selects `agent` and `knowledge`, and everything else except `native-abi` and `extended`, because it changes the workspace `Cargo.toml` (a `shared` path).
