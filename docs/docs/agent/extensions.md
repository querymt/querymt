# Extension Packages (Internals)

This page is for people changing QueryMT itself: it describes how the agent is
split into a kernel and feature packages, and how to add a feature package. An
application depends on `querymt-agent` only and does not write an extension:
`querymt_agent::` does not export the extension contract and `AgentBuilder`
takes none. An application extends the agent through:

- [hooks](hooks.md) (commands that run at fixed points of a turn),
- [middleware](middleware.md) (`AgentBuilder::middleware` and `[[middleware]]`),
- [tools and MCP servers](configuration.md#mcp-servers) (the `tools` list and the
  [MCP integration](../mcp.md)),
- [provider plugins](../plugins/index.md).

The kernel contract described here is internal to the workspace and can change
without a **BREAKING** entry for applications.

## What an extension is

An extension is a statically linked package. The composition root
(`querymt-agent`) builds it from its configuration section and installs it once,
before any session exists. It registers what it contributes in the runtime
builder; the kernel never names it.

## The four shapes of a contribution

| Shape | What it is | Example |
|-------|------------|---------|
| Call | A name with exactly one handler: an extension method or notification. | the `querymt/worktree/*` methods |
| Port | A kernel trait the kernel or another package asks for at run time. A single port has at most one provider; a list port collects providers in contribution order. | single: `SessionPlacement`, `ModelSelection`, `ScheduleControl`; list: `SessionTools`, `CommandCatalog`, `ModelSource` |
| Stage | A typed event raised at a fixed point. Handlers run in two steps, decide and then enrich. | the hook stages (`extension/hook_stages.rs`), repository knowledge delivery |
| Existing | The shapes that predate extensions: a `Tool` and a `MiddlewareFactory`. A tool can say what its call sets off afterwards. | the `delegate` tool |

The ports and stages live in `crates/agent-kernel/src/extension/`.

## The packages

```mermaid
flowchart BT
    core[agent-core, index, knowledge, sqlite, services] --> config[agent-config]
    config --> kernel[agent-kernel]
    kernel --> features["feature packages: mesh, worktree, delegation, skills, dotagents, hooks, scheduler, providers, middleware, acp"]
    kernel --> root[querymt-agent]
    features --> root
```

Cargo enforces the layering. A feature package depends on the kernel and the
packages below it, never on the root. The one edge between two feature packages
is dotagents to skills; the allowed edges are listed in
`scripts/agent-kernel-allowance.json`, which the kernel check reads.

## Add a feature package

The examples name `crates/agent-mesh`, which has every file a package can have.

1. Create `crates/agent-<name>` (package `querymt-agent-<name>`, lib
   `querymt_agent_<name>`) and add it to `members` in `Cargo.toml`. Depend on
   `querymt-agent-kernel` and lower packages only.
2. Implement `Extension` (`crates/agent-kernel/src/extension/contract.rs`):
   - `id` names the extension, unique within a runtime;
   - `install` registers the contributions in the `AgentRuntimeBuilder`, once;
   - `after` declares what must be running first, so it orders start and stop
     (stop runs in the reverse order);
   - `start` and `stop` run its background work.

   Give the package a `factory()` that the root can list.
3. List the factory in `querymt_agent::extensions()` (`crates/agent/src/lib.rs`).
   If the package is optional, add the dependency and its feature to
   `crates/agent/Cargo.toml`.
4. Add a `test-support` feature if other packages' tests need its fixtures; the
   root's tests name it in the `dev-dependencies` of `crates/agent/Cargo.toml`.
5. Add aliases `t-<name>` and `cl-<name>` to `.cargo/config.toml`.
6. CI: add the package to `areas.agent.packages` in `scripts/ci-areas.json` with its
   standalone group and checks, and a flag named like the package without the
   `querymt-` prefix to `codecov.yml`. The dependents come from the dependency graph;
   `python3 scripts/ci-changes.py check` fails when the package, its aliases, its
   flag and the data file disagree.
7. Run `cargo hakari generate` and `cargo hakari manage-deps` (see `AGENTS.md`).
8. Add the package to `scripts/arch-boundary.py` if its references to the kernel
   are to be measured.
9. Add a knowledge note under `crates/agent-<name>/knowledge/` and the files it
   explains to `.qmt/knowledge.toml` (see `crates/agent-mesh/knowledge/mesh.md`).
10. Start every log target with the package name (`querymt_agent_<name>::`), so
    that `RUST_LOG=querymt_agent=debug` covers it.

## The kernel check

`python3 scripts/check-agent-kernel.py` fails when:

- the kernel's production lines exceed the budget in
  `scripts/agent-kernel-allowance.json`;
- the kernel depends on a feature package, or a feature package depends on
  another one that the allowance file does not list;
- the public items of the kernel differ from `scripts/agent-kernel-public-api.txt`;
- the items that are public only under `test-support` differ from
  `scripts/agent-kernel-test-support.txt` or exceed their allowance;
- a kernel file names an item of a package that has left the kernel.

Run it after every kernel change; CI runs it in `test-agent.yml`. The current
numbers are in the allowance file and the two lists; `--measure` prints the
measured values and `--write-api` regenerates both lists, so a change to the
kernel's surface is a visible diff in review. Raising the budget needs a recorded
reason. `scripts/arch-boundary.py` measures references between packages from
SCIP indexes (see its header for the commands).

## Where to look

- `crates/agent-kernel/knowledge/README.md` maps the knowledge notes.
- Each package with a note keeps it in its own `knowledge/` directory.
