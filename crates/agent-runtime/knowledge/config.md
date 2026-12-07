---
id: agent-config
title: Agent configuration loading and validation
description: How an agent TOML config is parsed, env-interpolated, validated and anchored into a single-agent or quorum Config, and how tool selectors, permissions, prompts and quorum settings are modelled.
tags: config, toml, quorum, permissions, tools, validation
knowledge_paths: ["crates/agent-runtime/src/config/*.rs", "crates/agent-core/src/config/*.rs"]
knowledge_sources: ["crates/agent-runtime/src/config/loader.rs", "crates/agent-runtime/src/config/mod.rs", "crates/agent-runtime/src/config/quorum.rs", "crates/agent-runtime/src/config/single.rs", "crates/agent-runtime/src/config/delegates.rs"]
---

# Agent configuration loading and validation

An agent is configured by one TOML document that becomes a `Config`: either
`Config::Single(SingleAgentConfig)` or the deprecated `Config::Multi(QuorumConfig)`. A root agent
with delegates is now an `[agent]` document with `[[delegates]]` and `[agent.delegation]`. User-facing field
documentation is in `docs/docs/agent/configuration.md`; this note explains how loading works
and which checks run, so a change to a field or a check lands in the right place.

## Crate split

- `crates/agent-core/src/config/` holds the data shared with other crates: execution policy
  (`execution.rs`), MCP server and auth settings (`mcp.rs`), managed-workspace settings
  (`workspace.rs`) and `ApprovalNeed` (`approval.rs`).
- `crates/agent-runtime/src/config/` holds the document shapes and the loader: `single.rs`,
  `delegates.rs` (`DelegateConfig` and `DelegationSettings`, shared by both shapes),
  `quorum.rs`, `loader.rs`, `permissions.rs`, `tools.rs`, `prompt.rs`, `mesh.rs`,
  `extensions.rs` (skills, slash commands), `schema.rs` (JSON-schema helpers). `mod.rs`
  re-exports the agent-core types, so callers use `crate::config::*` for both.
- `hooks.rs` only re-exports the hook config types from `crate::hooks::config`.

## Loading pipeline

`load_config(source)` in `loader.rs` takes a `ConfigSource`: `Path` (a file; any `AsRef<Path>`
converts) or `Toml` (an inline string). Steps:

1. Parse the TOML into a `toml::Value`. Comments are gone after this.
2. `interpolate_toml_value` replaces `${VAR}` and `${VAR:-default}` in **string values only**.
   Names match `[A-Z_][A-Z0-9_]*`. An unset variable without a default is an error naming every
   missing variable (`interpolate_env_vars`).
3. `build_config_from_toml_value` removes a top-level `[profile]` table (catalog-only metadata,
   see the agent-profiles note), then discriminates: an `[agent]` table means single; a
   `[quorum]` or `[planner]` table means quorum; anything else is an error. `[agent]` together
   with `[quorum]` or `[planner]` is an error (two roots). Every quorum load logs
   `QUORUM_DEPRECATION_NOTICE`, which points to `[agent]`, `[[delegates]]` and
   `[agent.delegation]`.
4. The value is deserialized into the typed struct. Every config struct uses
   `deny_unknown_fields`, so a misspelled key is a load error, not a silent default.
5. Validation (below), then system-prompt resolution, then path anchoring.

File sources resolve prompt files relative to the config file's directory. Inline TOML has no
such directory, so it **rejects** `{ file = ... }` system parts
(`ensure_inline_system_parts`) and only validates template syntax of inline text. It also
rejects `file` vars.

## System prompts

`system` accepts a string or an ordered array mixing inline strings, `{ text, cache }` and
`{ file, cache? }` (`SystemPart`, `deserialize_system_parts` in `prompt.rs`). For file
sources, `resolve_system_parts` reads each file, interpolates env vars in its content,
validates the template (`crate::template::validate_template`) and keeps the cache hint.
After resolution the parts are all inline.

`[agent.vars]` and `[[delegates]] vars` (`VarSource`, `deserialize_vars` and `validate_vars` in
`config/vars.rs`) declare extra template variables read as `{{ vars.<name> }}`: a literal,
`{ env, default? }`, `{ file }` or `{ command, timeout_sec? }`. Each delegate's vars are the
agent's overlaid with its own, merged at load. Values are not read at load: at session creation
`SessionProvider::configure_new_session` awaits `template::resolve_template_vars`, which resolves
only the names the agent's prompts reference (a failure leaves the name undefined and logs a
warning), before the blocking render. Only config-declared vars exist: `.agents` members and
agents added through `querymt/agents/add` get none (`MemberSpec::check_external` refuses `vars`
with `RosterError::VarsNotAccepted`). The `.agents` `system-prompt.md` / `agents.md` bodies that
`dotagents::compose_prompt` appends are repository content: `TemplateVars::limit_to_parts` is set
to the configured part count first, so those parts neither select vars nor render them.

## Validation done at load time

- **Template variables**: `validate_template(content, declared)` accepts `vars.<name>` for the
  declared names (the agent's for the agent, the merged set for a delegate) and a bare `vars`,
  and rejects any other `vars.*` path and any `vars[...]` subscript (found in the token stream,
  `minijinja::machinery::tokenize`). Var names (`[A-Za-z_][A-Za-z0-9_]*`, at most 64 characters),
  the one-source rule and `timeout_sec` (1 to 60) are checked by `deserialize_vars`; a `file`
  var is anchored at the config folder (`anchor_vars`, `~` expanded) and is a load error for
  inline TOML (`reject_file_vars`); a `[quorum]` delegate with `vars` is rejected.
- **MCP servers** (`validate_mcp_servers`): names must be unique within a list, and each server
  passes `agent::mcp::validate_mcp_server`. The top-level list and each delegate's own list
  are checked separately.
- **Permissions** (`validate_permissions`): every `permissions.ask` / `always_ask` selector
  must name a configured MCP server (for MCP selectors; a delegate may name the top-level
  servers and its own) and, when `tools` is non-empty, must be covered by `tools`, because a
  tool the agent cannot see can never be approved. The error names the agent, field and entry.
- **Compaction** (`validate_compaction`, `CompactionConfig::validate`): a compaction
  `provider` without a `model` is refused for the root (`agent` / `planner`) and every
  delegate, at load time rather than when the policy deserializes, because sessions store
  their policy.
- **Single-agent delegation** (`validate_agent_delegation`): `[agent] snapshot_policy` must
  parse as a `SnapshotPolicy`; delegate IDs must be unique; each delegate's MCP servers and
  permissions pass the checks above; peer delegates are checked as below; and a delegate with
  `isolation = "isolated"` requires `[agent.workspace] enabled = true`.
  `[agent.delegation] max_parallel = 0` is a deserialization error (`NonZeroUsize`). A delegate
  whose `tools` select a `repo_knowledge_*` tool while `[agent.repository_knowledge] enabled`
  is false is rejected (`validate_delegate_repository_tools`); the root's `tools` are not checked.
- **Peer delegates** (`validate_peer_delegates`, both shapes): a delegate with `peer`
  requires `[mesh] enabled = true`.
- **Quorum delegate isolation** (`validate_delegate_isolation`): any delegate with
  `isolation = "isolated"` requires `[quorum.workspace] enabled = true`, and a delegate that
  selects a `repo_knowledge_*` tool requires `[quorum.repository_knowledge] enabled = true`.
  These checks make the mistake surface at load rather than at the first delegation.

## Session title model

`AgentSettings::session_title` (`single.rs`) is optional. Its provider and model
are required non-blank strings, `automatic` defaults to true, and optional
`reasoning_effort` uses the shared `querymt::chat::ReasoningEffort` enum. The
facade's `Agent::builder_from_config_with_dotagents` passes these settings through
`AgentConfigBuilder` into the owning `AgentConfig`. The title model is resolved
lazily via `AgentConfig::build_session_title_provider` using the local-only
provider snapshot; only registry configuration and credentials apply, not the
session's chat parameters or API-key override.

## Path anchoring

Only for file sources, relative paths are resolved against the config file's directory
(`anchored_at`): `workspace.storage_root` (a leading `~` is left alone for later expansion;
`crates/agent-core/src/config/workspace.rs`) and the `repository_knowledge` `root` and
`allowed_roots` (every relative path is joined, with no `~` handling;
`crates/agent-knowledge/src/settings.rs`). For a single agent the hook base directory is also
set to the config directory. Quorum configs anchor `quorum.workspace` and
`quorum.repository_knowledge`.

## Tool selectors

`ToolSpec` (`tools.rs`) is parsed once from a string: `shell` is `Builtin`, `server.tool` is
`McpSpecific`, `server.*` is `McpAll`. A `*` anywhere else is rejected, as are empty server or
tool segments. A bare name never matches an MCP tool. `ToolSet` is the normalized set
(built-in names plus per-server `All` or `Only`), with `contains` for a concrete `ToolRef` and
`covers` for a selector. `resolve_tools` turns an agent's selectors plus global and delegate
MCP lists into `ResolvedTools` and fails on an unknown built-in or MCP server name. For delegates
the known built-in names include the four `repo_knowledge_*` tools (`available_local_tool_names`).

## Approval permissions

`PermissionsConfig` (`ask`, `always_ask`, `timeout_sec`) converts to the runtime `Permissions`
via `to_permissions`. `Permissions::need(tool)` returns `ApprovalNeed::EveryCall` if the tool
is in `always_ask`, else `Session` if in `ask`, else `None`; hook decisions are merged by the
caller with `ApprovalNeed::stricter`. `Permissions::unmatched` reports `server.tool` entries
whose server is connected but exposes no such tool (typos).

## Delegates and delegation settings

`SingleAgentConfig` has `agent` (`AgentSettings`), `mcp`, `middleware`, `mesh`,
`remote_agents`, `dotagents` and `delegates` (`[[delegates]]`, the member agents the root can
delegate to). `AgentSettings::delegation` (`[agent.delegation]`) is a `DelegationSettings`
(`delegates.rs`): `wait_policy` (default `any`), `wait_timeout_secs` (600, the longest a running delegate may stay silent; 0 = off),
`cancel_grace_secs` (5), `max_parallel` (5, non-zero; delegations one parent session may run
at once, per session and not per runtime), `verification` (false) and an optional
`summary`. `[agent] snapshot_policy` covers the root and its delegates. How these settings are
used at runtime is in the delegation note.

A `DelegateConfig` carries `id`, `provider`, `model`, `api_key`, `description`,
`capabilities`, `tools`, `mode`, `system`, `parameters`, `mcp`, `middleware`, `execution`,
`skills`, `permissions`, `peer`, `isolation`, `vars` (merged with the agent's at load; see
"System prompts") and `repository_knowledge` (`DelegateRepositoryKnowledge`, whose only key `delivery` is a
`RepositoryKnowledgeDeliveryOverride`: optional `orientation`, `index_context`, `max_cards`,
`max_tokens` and `max_bytes` that replace the profile's delivery settings for that delegate);
the same entry shape is used by both config shapes.

## Quorum shape (deprecated)

`QuorumConfig` has `quorum` (`QuorumSettings`), `mcp`, `planner`, `delegates`, `mesh`,
`remote_agents` and `dotagents`. `QuorumSettings` keeps the old keys and defaults:
`delegation = true`, `verification = false`, `delegation_wait_policy = any`,
`delegation_wait_timeout_secs = 600`, `delegation_cancel_grace_secs = 5`,
`max_parallel_delegations = 5` (per parent session, like `max_parallel`), plus `cwd`, `snapshot_policy` and `delegation_summary`;
`workspace` and `repository_knowledge` are disabled unless enabled. When the agent is built
(`crates/agent/src/api/agent.rs`) they are lowered into the same `DelegationSettings`, and
`max_parallel_delegations = 0` is refused there. The planner carries `provider`, `model`,
`api_key`, `tools`, `mode`, `system`, `parameters`, `middleware`, `execution`, `skills` and
`permissions`.

`ExecutionPolicy` (agent-core) groups tool output limits, pruning, compaction, retry, rate
limit and snapshot settings and converts to `RuntimeExecutionPolicy`; what those settings do
is in the execution note.

## Invariants

- Unknown config keys are errors everywhere except the stripped `[profile]` table.
- Inline TOML never reads files.
- Validation failures happen at load time, with the agent and field named.
- `permissions` entries must be selectable by the same agent's `tools`.

Source: `crates/agent-runtime/src/config/loader.rs`, `tools.rs`, `permissions.rs`,
`prompt.rs`, `single.rs`, `delegates.rs`, `quorum.rs`, `mod.rs`; `crates/agent-core/src/config/`.
