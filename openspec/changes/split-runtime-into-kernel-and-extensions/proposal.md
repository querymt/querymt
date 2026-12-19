# Proposal

## Why

`querymt-agent-runtime` is one crate of 250k lines in 296 files (about 129k of them test code), and it has no boundary between the part every agent needs and the features built on it. `LocalAgentHandle` has `impl` blocks in 28 files and several hundred methods, `AgentConfig` carries the state of every feature, `SessionActor` handles 60 messages, and 783 `cfg(feature = "remote")` sites in 61 files weave the mesh into the turn loop. A test build of the crate peaks at 6.3 GB with one rustc process at 4.8 to 5.0 GB, and 8.1 GB in a fresh worktree (measured 2026-12-04 on `refact/agent-runtime`, task 1.1 of `split-agent-runtime-crate`).

The newest feature shows the cost. Model recipes (`add-model-recipes`, groups 1 to 12) had no package to go to, so recipe selection went into the session actor, the recipe service into a slot on `SessionProvider`, and the download state into a field of `LocalAgentHandle`.

`split-agent-runtime-crate` cuts the crate horizontally into a chain of four packages and leaves a 76k-line top package with the same structure. This change replaces it: the runtime becomes a small kernel plus feature packages that register with it, so a feature can be read, tested and compiled without the others.

## What Changes

- **A kernel package, `querymt-agent-kernel`.** It holds the session actor, the turn loop, tool dispatch, the event sink wiring, session storage access and an extension registry. It names no feature: no mesh, delegation, worktree, skills, hooks, scheduler or ACP code, and no `remote` feature.
- **An extension contract with four shapes.** A feature is a statically linked package that installs its contributions in the kernel at startup. A contribution is a named method or notification, a typed port that the kernel or another feature asks (one provider, or an ordered list), a handler of a typed stage such as the hook points, or a tool or turn middleware as today. A tool can also say what its call sets off afterwards, which is how delegation leaves the turn loop. An extension starts after the features it depends on, and extensions stop in the reverse order. The API is written, documented and tested before any feature moves behind it. No dynamic loading and no new ABI.
- **One feature is extracted first.** Straight after the method router is in place, the scheduler becomes a package of its own, end to end, and is measured. The result is reviewed before the mesh gateway and the turn-loop seams are built, because until then no compiler checks the boundary.
- **Feature packages built on the contract**, each with its own tests: `querymt-agent-mesh`, `querymt-agent-delegation`, `querymt-agent-worktree`, `querymt-agent-skills` (skills and slash commands), `querymt-agent-dotagents`, `querymt-agent-hooks`, `querymt-agent-scheduler`, `querymt-agent-providers` (auth, model inventory and model recipes), `querymt-agent-middleware` (the built-in middleware), `querymt-agent-acp` (the stdio front end, the dispatcher and the event-to-update translation; the WebSocket server stays in `querymt-agent`).
- **Two support packages:** `querymt-agent-config` (configuration types, loading and templates, data only) and `querymt-agent-testkit` (the test agent, mock provider and MCP harness; **not built in this change**, deferred and not dropped: deviations.md DEV-195, the user's answer Q2: "9.5 Q2: (d), as deferred, not dropped.1. No querymt-agent-testkit in this change. test_utils and the capability   fixtures stay in the kernel behind test-support. Not (a), (b) or (c).").
- **`querymt-agent` becomes the composition root.** It lists the extensions of a build and hosts the small ones (profiles, repository knowledge delivery, plugin update, the Rust `api`). `querymt-agent-runtime` is removed.
- **A mesh session gateway.** A gateway actor owned by the mesh package is the remote identity of a session. It owns the mesh routes, the published names, the event forwarders and the peer's turn authority, and calls the kernel's session handle. The session actor loses its mesh fields, its peer-only messages and every `cfg(feature = "remote")`. This is designed first and proven in place before any package moves (design, "SessionGateway").
- **`querymt/capabilities` is built from the registered extensions.** The method and notification lists are no longer maintained by hand, and the report types move to `querymt-agent-protocol-types`. Today 11 served methods are never listed (`querymt/worktree/{create,list,status,result,publish,remove,recover,archive}`, `querymt/updatePlugins`, `querymt/chat`, `querymt/tokenCount`).
- **Enforcement.** CI fails when the kernel exceeds a line budget, depends on a feature package, or changes its public items without the committed list of them changing, so feature code does not grow back into the kernel.
- **BREAKING** (mesh wire): the session messages between nodes are redefined by the mesh package. The name-only event subscription, the unused `after_source_seq` field and the session-id-less legacy form are removed. The wire error variant for a rejected model selection is renamed in the same step. A node on a build from before this change and a node after it cannot share sessions; each reports the other as an incompatible build.
- **BREAKING** (ACP, `querymt/capabilities`): `methods` gains the worktree methods and `querymt/updatePlugins` when their extension is present. `querymt/chat` and `querymt/tokenCount`, which only answered "not implemented", are removed and answer method-not-found.
- **BREAKING** (ACP, builds without a feature): every extension method of a feature that is not part of the build answers method-not-found (`-32601`). Most mesh and remote-session methods already do in a build without `remote`; the ones that still answer there (task 3.6 lists them) change to method-not-found.
- **BREAKING** (extension methods called without a client connection): the two elicitation-recovery methods are listed in `methods` and served only over a client connection today. Called through the Rust API, they answer the recovery-denied error instead of method-not-found.
- **BREAKING** (shutdown): features stop in the reverse of their start order. The scheduler stops first, then delegation and its delegate agents, then the mesh; today delegation and its delegates stop before the scheduler. Shutdown waits for each feature to stop, up to a deadline per feature and a cap in total; today it waits only for delegation.
- **BREAKING** (Rust API): `querymt_agent_runtime::` is removed. `querymt_agent::` is the one path for consumers and keeps its module layout; packages below it name each other directly. The closure of `AgentBuilder::middleware` takes the middleware factory context instead of the agent handle. Features that selected code inside the runtime (`remote`, `oauth`, `plugin-loaders`, `api`) select packages in `querymt-agent` instead.
- **BREAKING** (log and trace filters): moved code gets the crate prefix of its new package in its log target.
- **Dead code removed:** the `workspace_index_ready` catch-up emitted on an unguarded event subscription, which no production path reaches; the session actor's `ExtMethod` and `ExtNotification` messages, which answer a constant and are sent only by two tests; and the `register_in_dht` flag of a prepared session, which is always set.

## Non-goals

- **Dynamic loading of extensions** (shared libraries, wasm). The contract is a Rust trait; an ABI over it is a separate change if it is ever needed.
- **A wall-time or memory target.** Before and after are measured and reported, first for the one feature that is extracted early.
- **Changing the event vocabulary.** `AgentEventKind`, its typeshare output and the stored journal format stay as they are, including the `workspace_index_ready` variant. The code that turns events into ACP updates moves to the ACP package whole.
- **Changing configuration.** Every TOML and JSON key, default and error stays the same. Extensions read their typed section from `querymt-agent-config`; they do not claim sections at load time.
- **Extracting MCP client connections and compaction from the kernel.** Both are read on every turn and `attach-session-mcp-servers` is still open on the MCP code.
- **Rewriting tests.** Tests move with their code. Tests that need several features become integration tests of `querymt-agent`.
- **Moving snapshots and undo out of the kernel.** The prompt path and every tool call use them, and undo is served to mesh peers. The worktree package decides where a session lives; it does not own undo.
- **Compatibility with older mesh nodes, older `querymt_agent::` paths or older log filters.**
- **The four-package chain of `split-agent-runtime-crate`.** Its measurements, the `--lib --tests` aliases and its cut inventory are reused; its groups 2 to 5 are dropped.

## Capabilities

### New Capabilities

- `agent-extensions`: how optional features are composed into an agent runtime, how their presence is reported in `querymt/capabilities`, how extension methods are routed, the order in which extensions start and stop, and what a delegate or profile agent gets from its runtime.

### Modified Capabilities

- `mesh-actor-references`: a session reference is refused as not running from the moment its session stops; the legacy session request without a session id is no longer a distinct case; and it is stated, as today's behaviour, that a session loaded before its node joined a mesh is served after the join.
- `remote-session-sync`: subscribing to a remote session's events is acknowledged without waiting for the session's own queued work, and a subscription always names its relay directly.

## Impact

**Packages and features:**

| Package | Change | Features whose code changes |
|---|---|---|
| `querymt-agent-kernel` | New | `test-support` |
| `querymt-agent-config` | New | none (as built: the package has no features; it is exempt from the `test-support` feature sets, deviations.md DEV-196) |
| `querymt-agent-testkit` (not built in this change; deviations.md DEV-195, Q2) | Deferred | none |
| `querymt-agent-mesh` | New; depends on `querymt-remote` with `kameo-mesh`, `qr` | `remote-metrics`, `test-support` |
| `querymt-agent-delegation`, `querymt-agent-worktree`, `querymt-agent-skills`, `querymt-agent-dotagents`, `querymt-agent-hooks`, `querymt-agent-scheduler`, `querymt-agent-middleware`, `querymt-agent-acp` | New | `test-support` where other packages use their helpers |
| `querymt-agent-providers` | New; takes over the runtime's dependency on `querymt-recipes` | `oauth`, `plugin-loaders` |
| `querymt-recipes` | No source change; no longer a dependency of the kernel | none |
| `querymt-agent-protocol-types` | Gains the capability report types, unchanged | none |
| `querymt-agent-core` | Gains the typed map, the stage traits and the stage raiser of the extension contract | none |
| `querymt-agent-services` | Gains the delegation stage types and the wait types; `Tool` gets `after_call` and `restricted_definition`, both with defaults; `ToolContext` gets a typed extension map and loses its per-feature getters and `as_any` | none |
| `querymt-agent-runtime` | **Removed** | `remote`, `oauth`, `plugin-loaders`, `api`, `test-support` |
| `querymt-agent` | Composition root; `remote`, `oauth`, `plugin-loaders`, `api` become optional package dependencies | `remote`, `remote-metrics`, `oauth`, `plugin-loaders`, `api`, `dashboard-server`, `dashboard` |
| `querymt-remote` | `register_actor` call sites change; no API change expected | `kameo-mesh` |
| `querymt-cli`, `querymt-agent-py`, `querymt-mobile-ffi` | Updated to the new `querymt_agent::` paths | their `remote` forwarding |
| `querymt-gpui` | No source change expected; checked with `cargo t-gpui`, `cargo cl-gpui` | none |
| `querymt-workspace-hack` | Regenerated | none |

**Contracts:**
- **BREAKING:** mesh session wire messages, `querymt/capabilities` method list, method-not-found for absent features, the answer of the recovery methods without a client connection, shutdown order and waiting, `querymt_agent_runtime::` and `querymt_agent::` Rust paths, Cargo features of the removed package, log targets. Each gets an entry under "Unreleased" in `CHANGELOG.md`.
- Unchanged: TOML/JSON configuration, hook and middleware behaviour, tool behaviour, ACP session updates, the `querymt/recipes/*` methods with their error values, recipe model ids and the recipe fields of model list entries, provider wire shapes, the Extism plugin contract, the session DB schema, typeshare output (compared byte for byte), Python and mobile binding surfaces other than import paths inside the bindings' Rust code.

**Tooling and docs:**
- `Cargo.toml` members and default members, `.config/hakari.toml`, `crates/workspace-hack`.
- `.cargo/config.toml`: `t-<pkg>` and `cl-<pkg>` per new package; `t-runtime` and `cl-runtime` removed.
- `.github/workflows/test-agent.yml`, `scripts/ci-agent-affected.sh`, `codecov.yml`, `scripts/generate-types.sh`, `scripts/measure-agent-edit-loop.sh`, and a new kernel-boundary check script with its allowance file and the committed list of the kernel's public items.
- `AGENTS.md`, `openspec/config.yaml`, `docs/docs/agent/` (mesh log filters, hooks source paths, a new page on writing an extension), the knowledge notes under `crates/agent-runtime/knowledge` (moved to the packages they describe) and `.qmt/knowledge.toml`.

**Coordination:**
- `refact/agent-runtime` and its change `split-agent-runtime-crate` are superseded. Its baseline files and layering script are taken over; the branch is not merged.
- Open changes that edit runtime paths rebase over each extraction: `add-mesh-peer-access`, `redesign-gpui-mesh-page` (mesh, the gateway phase), `attach-session-mcp-servers`, `turn-session-tools-off`, `enforce-agent-modes`, `support-pi-lens-hooks`, `add-agents-slash-command`, `adopt-acp-subagents-cursors-usage`, `reduce-agent-harness-overhead`, `speed-up-session-history-reads`. Move commits are renames only.
- `add-model-recipes` has one task open, in its group 19; it rebases like the changes above. Its group 15 has landed, with the method `querymt/recipes/trustProvider`, and edited the files this change cuts for recipes (`agent/session_actor.rs` `apply_model_selection`, `session/recipes.rs`, `model_registry.rs`, `agent/handle/ext_recipes.rs`, `agent/recipe_downloads.rs`). The model selection seam (task 7.12) therefore waits for nothing and records what that group added.

**querymt-gpui:** no UI work. It may show the newly listed worktree methods as available where it gates on `methods`; that is checked in the last phase and reported, not changed here.
