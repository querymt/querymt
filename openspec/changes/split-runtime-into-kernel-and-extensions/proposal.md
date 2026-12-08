# Proposal

## Why

`querymt-agent-runtime` is one crate of 246k lines in 294 files (about 130k of them test code), and it has no boundary between the part every agent needs and the features built on it. `LocalAgentHandle` has `impl` blocks in 28 files and about 300 methods, `AgentConfig` carries the state of every feature, `SessionActor` handles 57 messages, and 847 `cfg(feature = "remote")` sites in 61 files weave the mesh into the turn loop. A test build of the crate peaks at 6.3 GB with one rustc process at 4.8 to 5.0 GB, and 8.1 GB in a fresh worktree (measured 2026-12-04 on `refact/agent-runtime`, task 1.1 of `split-agent-runtime-crate`).

The newest feature shows the cost. Model recipes (`add-model-recipes`, groups 1 to 12) had no package to go to, so recipe selection went into the session actor, the recipe service into a slot on `SessionProvider`, and the download state into a field of `LocalAgentHandle`.

`split-agent-runtime-crate` cuts the crate horizontally into a chain of four packages and leaves a 76k-line top package with the same structure. This change replaces it: the runtime becomes a small kernel plus feature packages that register with it, so a feature can be read, tested and compiled without the others.

## What Changes

- **A kernel package, `querymt-agent-kernel`.** It holds the session actor, the turn loop, tool dispatch, the event sink wiring, session storage access and an extension registry. It names no feature: no mesh, delegation, worktree, skills, hooks, scheduler or ACP code, and no `remote` feature.
- **An extension contract.** A feature is a statically linked package that registers contributions with the kernel at startup: extension methods and notifications, background services with start and stop, tools, turn middleware, lifecycle interceptors, session endpoints, turn principals, model and provider sources, model selection resolvers, prompt contributors and event projectors. No dynamic loading and no new ABI.
- **Feature packages built on the contract**, each with its own tests: `querymt-agent-mesh`, `querymt-agent-delegation`, `querymt-agent-worktree`, `querymt-agent-skills` (skills and slash commands), `querymt-agent-dotagents`, `querymt-agent-hooks`, `querymt-agent-scheduler`, `querymt-agent-providers` (auth, model inventory and model recipes), `querymt-agent-middleware` (the built-in middleware), `querymt-agent-acp` (stdio and WebSocket front ends and the event-to-update translation).
- **Two support packages:** `querymt-agent-config` (configuration types, loading and templates, data only) and `querymt-agent-testkit` (the test agent, mock provider and MCP harness).
- **`querymt-agent` becomes the composition root.** It lists the extensions of a build and hosts the small ones (profiles, repository knowledge delivery, plugin update, the Rust `api`). `querymt-agent-runtime` is removed.
- **A mesh session gateway.** A gateway actor owned by the mesh package is the remote identity of a session. It owns the mesh routes, the published names, the event forwarders and the peer's turn authority, and calls the kernel's session handle. The session actor loses its mesh fields, its peer-only messages and every `cfg(feature = "remote")`. This is designed first and proven in place before any package moves (design, "SessionGateway").
- **`querymt/capabilities` is built from the registered extensions.** The method and notification lists are no longer maintained by hand. Today 11 served methods are never listed (`querymt/worktree/{create,list,status,result,publish,remove,recover,archive}`, `querymt/updatePlugins`, `querymt/chat`, `querymt/tokenCount`).
- **Enforcement.** CI fails when the kernel exceeds a line budget or names a feature, so a new feature is a new package.
- **BREAKING** (mesh wire): the session messages between nodes are redefined by the mesh package. The name-only event subscription, the unused `after_source_seq` field and the session-id-less legacy form are removed. A node on a build from before this change and a node after it cannot share sessions; each reports the other as an incompatible build.
- **BREAKING** (ACP, `querymt/capabilities`): `methods` gains the worktree methods and `querymt/updatePlugins` when their extension is present. `querymt/chat` and `querymt/tokenCount`, which only answered "not implemented", are removed and answer method-not-found.
- **BREAKING** (ACP, builds without a feature): every extension method of a feature that is not part of the build answers method-not-found (`-32601`). Most mesh and remote-session methods already do in a build without `remote`; the ones that still answer there (task 2.6 lists them) change to method-not-found.
- **BREAKING** (Rust API): `querymt_agent_runtime::` is removed. `querymt_agent::` paths change to the new module layout; there are no compatibility re-exports. Features that selected code inside the runtime (`remote`, `oauth`, `plugin-loaders`, `api`) select packages in `querymt-agent` instead.
- **BREAKING** (log and trace filters): moved code gets the crate prefix of its new package in its log target.
- **Dead code removed:** the `workspace_index_ready` catch-up emitted on an unguarded event subscription, which no production path reaches.

## Non-goals

- **Dynamic loading of extensions** (shared libraries, wasm). The contract is a Rust trait; an ABI over it is a separate change if it is ever needed.
- **A wall-time or memory target.** Before and after are measured and reported.
- **Changing the event vocabulary.** `AgentEventKind`, its typeshare output and the stored journal format stay as they are, including the `workspace_index_ready` variant. Only the code that turns events into ACP updates is split by owner.
- **Changing configuration.** Every TOML and JSON key, default and error stays the same. Extensions read their typed section from `querymt-agent-config`; they do not claim sections at load time.
- **Extracting MCP client connections and compaction from the kernel.** Both are read on every turn and `attach-session-mcp-servers` is still open on the MCP code.
- **Rewriting tests.** Tests move with their code. Tests that need several features become integration tests of `querymt-agent`.
- **Compatibility with older mesh nodes, older `querymt_agent::` paths or older log filters.**
- **The four-package chain of `split-agent-runtime-crate`.** Its measurements, the `--lib --tests` aliases and its cut inventory are reused; its groups 2 to 5 are dropped.

## Capabilities

### New Capabilities

- `agent-extensions`: how optional features are composed into an agent runtime, how their presence is reported in `querymt/capabilities`, how extension methods are routed, and the order in which extensions start and stop.

### Modified Capabilities

- `mesh-actor-references`: a session reference is refused as not running from the moment its session stops; the legacy session request without a session id is no longer a distinct case.
- `remote-session-sync`: subscribing to a remote session's events is acknowledged without waiting for the session's own queued work, and a subscription always names its relay directly.

## Impact

**Packages and features:**

| Package | Change | Features whose code changes |
|---|---|---|
| `querymt-agent-kernel` | New | `test-support` |
| `querymt-agent-config` | New | `test-support` |
| `querymt-agent-testkit` | New | none |
| `querymt-agent-mesh` | New; depends on `querymt-remote` with `kameo-mesh`, `qr` | `remote-metrics`, `test-support` |
| `querymt-agent-delegation`, `querymt-agent-worktree`, `querymt-agent-skills`, `querymt-agent-dotagents`, `querymt-agent-hooks`, `querymt-agent-scheduler`, `querymt-agent-middleware`, `querymt-agent-acp` | New | `test-support` where other packages use their helpers |
| `querymt-agent-providers` | New; takes over the runtime's dependency on `querymt-recipes` | `oauth`, `plugin-loaders` |
| `querymt-recipes` | No source change; no longer a dependency of the kernel | none |
| `querymt-agent-runtime` | **Removed** | `remote`, `oauth`, `plugin-loaders`, `api`, `test-support` |
| `querymt-agent` | Composition root; `remote`, `oauth`, `plugin-loaders`, `api` become optional package dependencies | `remote`, `remote-metrics`, `oauth`, `plugin-loaders`, `api`, `dashboard-server`, `dashboard` |
| `querymt-remote` | `register_actor` call sites change; no API change expected | `kameo-mesh` |
| `querymt-cli`, `querymt-agent-py`, `querymt-mobile-ffi` | Updated to the new `querymt_agent::` paths | their `remote` forwarding |
| `querymt-gpui` | No source change expected; checked with `cargo t-gpui`, `cargo cl-gpui` | none |
| `querymt-workspace-hack` | Regenerated | none |

**Contracts:**
- **BREAKING:** mesh session wire messages, `querymt/capabilities` method list, method-not-found for absent features, `querymt_agent_runtime::` and `querymt_agent::` Rust paths, Cargo features of the removed package, log targets. Each gets an entry under "Unreleased" in `CHANGELOG.md`.
- Unchanged: TOML/JSON configuration, hook and middleware behaviour, tool behaviour, ACP session updates, the `querymt/recipes/*` methods with their error values, recipe model ids and the recipe fields of model list entries, provider wire shapes, the Extism plugin contract, the session DB schema, typeshare output (compared byte for byte), Python and mobile binding surfaces other than import paths inside the bindings' Rust code.

**Tooling and docs:**
- `Cargo.toml` members and default members, `.config/hakari.toml`, `crates/workspace-hack`.
- `.cargo/config.toml`: `t-<pkg>` and `cl-<pkg>` per new package; `t-runtime` and `cl-runtime` removed.
- `.github/workflows/test-agent.yml`, `scripts/ci-agent-affected.sh`, `codecov.yml`, `scripts/generate-types.sh`, `scripts/measure-agent-edit-loop.sh`, and a new kernel-boundary check script.
- `AGENTS.md`, `openspec/config.yaml`, `docs/docs/agent/` (mesh log filters, hooks source paths, a new page on writing an extension), the knowledge notes under `crates/agent-runtime/knowledge` (moved to the packages they describe) and `.qmt/knowledge.toml`.

**Coordination:**
- `refact/agent-runtime` and its change `split-agent-runtime-crate` are superseded. Its baseline files and layering script are taken over; the branch is not merged.
- Open changes that edit runtime paths rebase over each extraction: `add-mesh-peer-access`, `redesign-gpui-mesh-page` (mesh, the gateway phase), `attach-session-mcp-servers`, `turn-session-tools-off`, `enforce-agent-modes`, `support-pi-lens-hooks`, `add-agents-slash-command`, `adopt-acp-subagents-cursors-usage`, `reduce-agent-harness-overhead`, `speed-up-session-history-reads`. Move commits are renames only.
- `add-model-recipes` has groups 13 to 19 open. Its group 15 edits the files this change cuts for recipes (`agent/session_actor.rs` `apply_model_selection`, `session/recipes.rs`, `model_registry.rs`, `agent/handle/ext_recipes.rs`, `agent/recipe_downloads.rs`) and adds the method `querymt/recipes/trustProvider`. The model selection seam (task 6.8) starts after group 15 has landed. If its task 15.4 lands after task 1.4 of this change, 15.4 regenerates `baseline/capabilities/` in the same commit. The other open groups rebase like the changes above.
- The working tree on `feat/gpui_mesh` has uncommitted edits in nine runtime files (mesh handle, admission, `api/mesh`, `control/mesh`) and six `querymt-remote` files; the gateway phase starts after that branch lands.

**querymt-gpui:** no UI work. It may show the newly listed worktree methods as available where it gates on `methods`; that is checked in the last phase and reported, not changed here.
