# Proposal

## Why

A delegate cannot use repository knowledge today. Listing `repo_knowledge_query` in a `[[delegates]]` entry fails loading with `Unknown local tool: repo_knowledge_query`, even when `[agent.repository_knowledge] enabled = true`, because delegate tool names are checked against a fixed list that never contains the repository tools. This is what made the `coder-team` profile fail with "Invalid params" in QueryMT Desktop when its explorer was given the tools.

Automatic delivery is also all-or-nothing: `[agent.repository_knowledge.delivery]` applies to the root and every delegate alike. A profile cannot give orientation cards to a read-only explorer without also spending the context budget of its coders, whose isolated worktrees start with a cold index.

## What Changes

- The four names `repo_knowledge_query`, `repo_knowledge_get`, `repo_knowledge_list` and `repo_knowledge_stats` become valid tool selectors for delegates: in `[[delegates]] tools`, in a local member added with `querymt/agents/add`, and in the deprecated `[planner] tools` of a `[quorum]` configuration (which fails on them today for the same reason).
- A delegate that selects a repository tool while repository knowledge is not enabled for the runtime is rejected with an error naming the delegate, the tool and `[agent.repository_knowledge] enabled`. The root agent's `tools` list keeps today's behaviour (the names are accepted and the tools are simply not offered).
- New optional table `[delegates.repository_knowledge.delivery]` with the keys `orientation`, `index_context`, `max_cards`, `max_tokens` and `max_bytes`. Each key that is set replaces the profile's `[agent.repository_knowledge.delivery]` value for that delegate; an absent key inherits it. `querymt/agents/add` accepts the same table for a local member, because it takes the keys of a `[[delegates]]` entry.
- Automatic delivery (orientation, index enrichment, the per-turn budget, post-compaction re-delivery and the session-start warm-up) is decided per agent from these effective settings. The index, the knowledge root, the indexing limits and the tools stay shared by the whole runtime.
- The "retrieval tools are excluded" warning is emitted only when no agent of the runtime can use `repo_knowledge_query` and `repo_knowledge_get`. Until now it is logged for every session of every agent that does not list them, which would be noise for every orchestrator and coder of a profile whose explorer has the tools.
- The shipped `coder-team` profile (`crates/agent/examples/confs/coder_team.toml`, embedded in `qmtcode`) enables repository knowledge, gives its explorer the four repository tools, and turns orientation on for the explorer only. In a checkout without `.qmt/knowledge.toml` nothing changes.
- New Rust API: `DelegateConfigBuilder::repository_delivery(..)` and a public delivery-override type in `querymt-agent-knowledge`, re-exported through `querymt-agent-runtime` and `querymt-agent`.

No change is **BREAKING**: every configuration that loads today keeps loading with the same behaviour, apart from the `coder-team` profile change above and the narrower warning.

## Non-goals

- Enabling or disabling repository knowledge per delegate. `enabled`, `root`, `allowed_roots`, the indexing limits and `max_response_bytes` stay profile-wide. A delegate with an empty `tools` list is still offered all four repository tools when the feature is on.
- Rejecting repository tool names in the **root** agent's `tools` list while the feature is disabled. The root does not validate built-in names today, and the documented rollback (set `enabled = false`) relies on it.
- Repository knowledge for `.agents` protocol delegation targets and for remote agents. Protocol targets are built without the runtime's repository knowledge, and a remote agent uses its own node's configuration.
- Pre-warming the index for a delegate before its first session exists (for example at root session start). A delegate's first orientation may wait for a cold index within the existing bound.
- Showing the load error's message in QueryMT Desktop instead of the bare "Invalid params". That is a `querymt-gpui` change worth its own proposal; after this change the profile that triggered it loads.
- Changing any requirement of the unarchived change `add-portable-repository-knowledge`. This change adds behaviour for rosters and leaves its requirements as they are.

## Capabilities

### New Capabilities

- `delegate-repository-knowledge`: how repository knowledge reaches the delegates of a runtime: which tool selectors a delegate may use and when they are rejected, per-delegate retrieval guidance, per-agent automatic delivery and warm-up, and the runtime-wide "tools excluded" report.

### Modified Capabilities

- `agent-configuration`: a `[[delegates]]` entry accepts the new `repository_knowledge.delivery` table (keys, types, defaults, limits and invalid values).

## Impact

- **Packages**
  - `querymt-agent-knowledge`: delivery-override type and its merge with the profile's delivery settings.
  - `querymt-agent-runtime` (CI features `remote,oauth,plugin-loaders,api`): `DelegateConfig`, member lowering and member checks, per-agent delivery settings on the agent configuration, the delivery stages, the session-start warm-up, the runtime-wide "retrieval is usable" marker, the roster `add` path. No `cfg(feature)` path gains or loses code.
  - `querymt-agent` (CI features `dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`): `AgentBuilder`, `DelegateConfigBuilder`, the embedded `coder_team.toml` profile and its load test.
  - `querymt-agent-py`: `SubagentError.code` gains `repository_knowledge_disabled` for the new rejection (today it would read `error`).
  - `querymt-mobile-ffi`: downstream of `querymt-agent`; compile check only.
  - `querymt-gpui`: no change. It sends `querymt/agents/add` payloads as JSON and does not type the new key.
- **TOML/JSON config**: new optional table `[delegates.repository_knowledge.delivery]`; `repo_knowledge_*` accepted in delegate `tools`. The generated JSON schema of the configuration gains the table.
- **ACP**: `querymt/agents/add` with `kind: "local"` accepts `repository_knowledge.delivery` and the `repo_knowledge_*` selectors. Additive; no response shape changes.
- **Public Rust API**: additive (`DelegateConfigBuilder::repository_delivery`, the override type, a new variant of the `#[non_exhaustive]` `RosterError`).
- **Python bindings**: one new `SubagentError.code` value, `repository_knowledge_disabled` (additive; `querymt_agent.pyi` lists it).
- **Hooks, middleware, provider wire shapes, Extism contract, session DB schema, typeshare types**: unchanged.
- **Docs**: `docs/docs/agent/configuration.md`, `docs/docs/agent/repository_knowledge.md` (delegates, rollback note), `crates/agent-runtime/knowledge/config.md` and `delegation.md`, `crates/agent-knowledge/knowledge/repository-knowledge.md`, `CHANGELOG.md` (Unreleased).
