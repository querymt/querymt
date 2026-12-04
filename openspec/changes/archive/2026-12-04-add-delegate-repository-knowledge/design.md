# Design

## Context

See proposal.md for the motivation. The facts below were read from the code and reproduced where noted.

**Why a delegate cannot list the tools today.** Delegate tool selectors are checked by `crates/agent-runtime/src/config/tools.rs` `resolve_tools` against the set returned by `crates/agent-runtime/src/delegation/member.rs` `available_local_tool_names`: the names of `builtin_tool_names()` plus `skill`. The four repository tools are not built-in tools in that sense. `crates/agent-runtime/src/agent/agent_config_builder.rs` `AgentConfigBuilder::with_repository_knowledge` adds them to an agent's tool registry only when a registry is bound. Three callers hit the fixed set: `crates/agent/src/api/agent.rs` `AgentBuilder::lower_delegates` (`[[delegates]]` of `[agent]` and `[quorum]`), the quorum planner in `Agent::builder_from_quorum_config` (same file), and `crates/agent-runtime/src/agent/handle/roster_changes.rs` `LocalAgentHandle::local_runtime_member` (`querymt/agents/add`). Reproduced with `profiles::tests::coder_team_profile_loads` after adding the tools to the explorer: `Unknown local tool: repo_knowledge_query`.

**The root is not checked.** `Agent::builder_from_config_with_dotagents` stores `[agent] tools` with `AgentBuilder::tool_specs` and never resolves built-in names, so a root that lists the repository tools loads whether or not the feature is on. `runtime_tests::api_builders::repository_knowledge_coder_example_loads_and_rolls_back_by_disabling` relies on that.

**Delegates already share the runtime's registry.** `AgentBuilder::build` creates one `RepositoryKnowledgeRegistry` from the profile settings and passes it to the root builder and to `DelegateBuildParams::repository_knowledge`; `member.rs` `inherit_runtime` binds it to every member with `RuntimeScope::Inherit`. Members with `RuntimeScope::Standalone` (`.agents` protocol targets, `MemberBuildSpec::from_protocol_plan`) do not get it.

**Delivery reads the shared settings.** Every delivery decision reads `registry.settings()`: `crates/agent-runtime/src/agent/repository_delivery.rs` `restore_state_of`, `allocate`, `orientation_contexts`, `index_contexts` and `post_compaction_contexts`, and the warm-up filter in `crates/agent-runtime/src/agent/session_materializer.rs` (`registry.settings().delivery_active()` before `spawn_prewarm`). The tools use `registry.settings()` too (`crates/agent-services/src/tools/builtins/repo_knowledge.rs` `bind`), but only for the response budget and result limit, which stay shared.

**Guidance and the mismatch warning are already per agent.** `repository_delivery.rs` `policy_applies` and `attach_policy` look at one agent's tool registry and tool policy. `attach_policy` logs `repository knowledge is enabled but repo_knowledge_query/get are not usable` for each new session of an agent that excludes the tools (`session_materializer.rs` calls it on create and on fork).

**Existing validation points.** `crates/agent-runtime/src/config/loader.rs` `validate_agent_delegation` rejects, at load time, a delegate that is `isolated` without `[agent.workspace] enabled`. `member.rs` `MemberBuildSpec::check_against` rejects the same case for every member that is built (`RosterError::IsolationWithoutWorkspace`), which covers `querymt/agents/add` and delegates added through the Rust builder. `RosterError` is `#[non_exhaustive]`.

## Goals / Non-Goals

**Goals:**

- One rule for "which repository tool names may a delegate select", used by all three callers above.
- One place that decides a member's effective delivery settings, read by every delivery stage and by the warm-up.
- The disabled-feature rejection uses the two existing validation points instead of a new one.

**Non-Goals:**

- A second registry, index or root per delegate. All agents keep sharing the profile's registry.
- Changing what `repo_knowledge_*` tools return, or their response budget, per delegate.
- Changing `builtin_tool_names()` and its baseline fixture (`crates/agent-runtime/tests/fixtures/builtin_tool_names_baseline.txt`).

## Decisions

### D1. Repository tool names are always known; enablement is a separate check

`available_local_tool_names` adds `crate::tools::builtins::REPOSITORY_TOOL_NAMES`. `resolve_tools` then accepts them for configured delegates, for the quorum planner and for `querymt/agents/add`, with no change to its callers. `builtin_tool_names()` is not changed, so the baseline fixture stays valid.

Whether the feature is on is checked separately (D2), not by making the name set depend on it.

*Alternative considered:* pass "enabled" into `lower_delegates` and extend the name set only then. Rejected: in `builder_from_config_with_dotagents` the delegates are lowered before `builder.repository_knowledge` is set, `local_runtime_member` would need the same logic again, and an unknown-name error ("Unknown local tool") is the wrong message for a known tool whose feature is off.

### D2. A delegate that selects a repository tool without the feature is rejected at the two existing validation points

Decided with the user: fail, do not warn.

- **Load time.** `loader.rs` `validate_agent_delegation` and, for a quorum configuration, a check next to `validate_delegate_isolation` reject a delegate whose `tools` contain a repository tool name while `repository_knowledge.enabled` is false. The message names the delegate, the tool and `[agent.repository_knowledge] enabled` (`[quorum.repository_knowledge] enabled` for a quorum configuration).
- **Build time.** `MemberBuildSpec::check_against` returns the new `RosterError::RepositoryKnowledgeDisabled { id, tool }` when `scope == RuntimeScope::Inherit`, the spec's tools contain a repository tool name and `ctx.params.repository_knowledge` is `None`. `build_local_member` already calls `check_against` first, so this covers `querymt/agents/add` (the roster is left unchanged, as for `IsolationWithoutWorkspace`) and delegates added with `AgentBuilder::delegate`. `local_runtime_member` keeps typed roster errors typed, so the ACP error carries this message.
- `crates/py/querymt-agent-py/src/lib.rs` `subagent_code` maps the variant to `repository_knowledge_disabled`.

The root is left as it is (see Context). The asymmetry is deliberate and documented: the root never validated built-in names, and changing that would break the documented rollback of root-only profiles.

*Alternative considered:* accept and log a warning, like the root. Rejected by the user: the delegate's prompt would tell it to use tools that are not there, and nothing in the client would say why.

*Consequence:* turning the feature off in a profile whose delegates list the tools fails loading until the tools are removed from those delegates. The docs' rollback paragraph says so.

### D3. A delivery override type in `querymt-agent-knowledge`, a config wrapper in `querymt-agent-runtime`

- `crates/agent-knowledge/src/settings.rs` gains `RepositoryKnowledgeDeliveryOverride`: the five fields of `RepositoryKnowledgeDeliverySettings` as `Option`s, `Default` (all `None`), `Deserialize`, `Serialize`, `JsonSchema`, `deny_unknown_fields`, and `apply(&self, base: &RepositoryKnowledgeDeliverySettings) -> RepositoryKnowledgeDeliverySettings`. The caps stay where they are, in `effective_max_cards`/`_tokens`/`_bytes`, so an override is capped exactly like a profile value.
- `crates/agent-runtime/src/config/delegates.rs` gains `DelegateRepositoryKnowledge { delivery: RepositoryKnowledgeDeliveryOverride }` (`#[serde(default, deny_unknown_fields)]`) and the field `DelegateConfig::repository_knowledge` (`#[serde(default)]`). The hand-written `Debug` of `DelegateConfig` prints it.
- `MemberBuildSpec` gains `repository_delivery: RepositoryKnowledgeDeliveryOverride`, set by `from_delegate_config` and by the new `DelegateConfigBuilder::repository_delivery` (`crates/agent/src/api/config.rs`). `from_protocol_plan` leaves the default.

The wrapper table has `delivery` as its only key on purpose: `enabled`, `root` and the limits are profile-wide (proposal, Non-goals), and `deny_unknown_fields` turns `[delegates.repository_knowledge] enabled = ...` into a load error instead of a silently ignored key.

*Alternative considered:* reuse `RepositoryKnowledgeDeliverySettings` for the delegate table. Rejected: its `serde(default)` fills absent keys with the built-in defaults, so "absent inherits the profile value" cannot be expressed.

### D4. Each agent configuration carries its effective delivery settings

- `AgentConfigBuilder` gains `with_repository_delivery_override(RepositoryKnowledgeDeliveryOverride)`. `AgentConfigBuilder::build` resolves `AgentConfig::repository_delivery: Option<RepositoryKnowledgeDeliverySettings>`: `None` without a registry, otherwise the override applied to `registry.settings().delivery`. Resolving in `build` makes the order of the two builder calls irrelevant.
- `inherit_runtime` passes `spec.repository_delivery` next to the registry.
- `AgentConfig::repository_delivery()` returns the resolved settings. All readers listed in Context switch from `registry.settings()` to it: the stage switches (`orientation`, `index_context`, `any_enabled`), `effective_max_cards` and `DeliveryBudget::new`. The warm-up filter in `session_materializer.rs` uses it too, so a session pre-warms only when its own agent has a stage on.
- The registry's `delivery_active`/`orientation_active`/`index_context_active` helpers on `RepositoryKnowledgeSettings` stay for the root-level config tests and the evaluation code; no delivery stage calls them afterwards.

```mermaid
flowchart LR
    P["[agent.repository_knowledge.delivery]"] --> R[registry.settings.delivery]
    R --> ROOT["root AgentConfig.repository_delivery"]
    R --> M{"override.apply"}
    D["[delegates.repository_knowledge.delivery]"] --> M
    M --> DEL["delegate AgentConfig.repository_delivery"]
    ROOT --> S1["orientation / index_context / budget / warm-up (root sessions)"]
    DEL --> S2["orientation / index_context / budget / warm-up (delegate sessions)"]
```

Delivery diagnostics (`registry.diagnostics()`) stay one set of counters per registry, shared by all agents.

*Alternative considered:* give each delegate its own registry built from merged settings. Rejected: one registry per checkout key is what serializes refreshes and shares the index; two registries would open the same index file twice.

### D5. The "retrieval tools excluded" warning asks the runtime, not the agent

A runtime-scoped marker (`Arc<AtomicUsize>`, a count of the agents that can use both retrieval tools) is created in `AgentBuilder::build` next to the registry and handed to the root's `AgentConfigBuilder` and to `DelegateBuildParams`. `AgentConfigBuilder::build` increments it, and records on the built `AgentConfig` that it did (`counted_in_retrieval_usable`), when the agent it builds has a registry and `knowledge::repository::policy::should_attach` holds for its tool registry and tool policy. `attach_policy` logs the warning only when no agent other than the session's own is counted (`AgentConfig::another_agent_has_retrieval_tools`). A count rather than a boolean keeps the agent's own build-time contribution out of its own report, which the existing test below needs (it denies `repo_knowledge_get` on an already built configuration); see DEV-1.

Configured members are built in `delegation/root.rs` `build_roster` before any session exists, so the marker is final by the time the first session is created. A member added at runtime sets it when it is built.

The marker does not live inside `RepositoryKnowledgeRegistry`: a registry can be shared between runtimes (`AgentBuilder::repository_knowledge_registry`), and the report is about one runtime.

`repository_delivery.rs` test `excluded_retrieval_tools_are_reported_as_a_configuration_mismatch` keeps passing unchanged: a single agent without the tools is a runtime where no agent has them.

*Alternative considered:* leave the per-agent warning. Rejected: with D1 it becomes normal for the orchestrator and coders of a profile to exclude tools its explorer has, and the shipped `coder-team` profile would log the warning for every root session and every delegation.

### D6. `coder-team` uses the feature for its explorer only

Decided with the user. `crates/agent/examples/confs/coder_team.toml` gets `[agent.repository_knowledge] enabled = true` (no profile-level delivery), the four tools in the explorer's `tools`, one line in the explorer's prompt, and `[delegates.repository_knowledge.delivery] orientation = true` under the explorer. The explorer runs `shared`, in the root's checkout, so its index is not rebuilt per delegation. The coder and reviewer run in fresh worktrees and get neither cards nor a warm-up.

`profiles::tests::coder_team_profile_loads` is extended. The profile is embedded in `qmtcode` (`crates/agent/src/profiles.rs` `STANDARD_CODER_TEAM_CONFIG`), so this changes a shipped default; `CHANGELOG.md` records it.

### Affected builds

`querymt-agent-knowledge`, `querymt-agent-runtime` and `querymt-agent` change; no `cfg(feature)` gate is added or moved. `querymt-agent-py` gets one match arm and a `.pyi` line. `querymt-mobile-ffi` only recompiles. Provider plugins (wasm32-wasip1) do not depend on these crates. No new dependency, no session DB migration.

## Risks / Trade-offs

- [A delegate's first orientation meets a cold index when the root has no delivery stage on] → The existing bounds apply (`WARMUP_TIMEOUT`, 8 s, while the session's own warm-up runs; `DELIVERY_TIMEOUT`, 1.5 s, otherwise) and the turn proceeds without a card. Pre-warming from the root session is left out (proposal, Non-goals).
- [Rollback by `enabled = false` now fails for profiles whose delegates list the tools] → The error names the delegate, the tool and the key; the docs' rollback paragraph lists the extra step. Chosen deliberately (D2).
- [Root and delegates treat a disabled feature differently] → Documented in `docs/docs/agent/repository_knowledge.md`; aligning the root is a separate, breaking change.
- [An isolated delegate with a delivery stage on builds an index for every new worktree] → Off unless a profile asks for it; the docs warn about it next to the new key, and `coder-team` does not do it.
- [`add-portable-repository-knowledge` is not archived, so its capabilities are not in `openspec/specs/` yet] → This change adds its own capability and does not write deltas against those. D5 narrows when the warning of its requirement "Tool allowlists remain authoritative" fires (only for rosters); its scenario and test keep passing. If that change is archived first, nothing here needs to move.
- [The marker of D5 is set at build time and ignores later per-session allow/deny changes] → Same rule as the guidance itself, which is attached once from the agent's configured tool policy.

## Migration Plan

Additive; no migration. Existing configurations load unchanged. Users of the embedded `coder-team` profile get repository knowledge for the explorer on the next `qmtcode` build; in a checkout without `.qmt/knowledge.toml` nothing is read or built. Rollback of this change is a plain revert: no persisted state depends on it.
