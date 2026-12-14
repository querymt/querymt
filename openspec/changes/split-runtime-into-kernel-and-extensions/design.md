# Design

## Context

See proposal.md (Why). This section records the measured state the decisions rest on. Line counts are `wc -l` on `refact/agent-runtime-ext` at `6e6b54e9a` on 2026-12-10, comments and blanks included, tests included unless stated. `crates/agent-runtime`, `crates/agent` and `crates/agent-services` are the same there and on `main` at `441edba2e` (`git diff --stat` is empty), so the mesh work of `feat/gpui_mesh` and the recipe code of `add-model-recipes` are in the numbers. A gated site is a line that contains the literal `cfg(feature = "remote")`.

**Size by area** (`crates/agent-runtime/src`, 250k lines, 296 files):

| Area | Lines | Area | Lines |
|---|---|---|---|
| `agent/execution/` | 26.6k | `skills/` | 7.7k |
| `agent/handle/` | 24.5k | `config/` | 6.5k |
| `agent/remote/` | 22.4k | `hooks/` | 5.8k |
| `acp/` | 21.5k | `control/` | 6.0k |
| `agent/*.rs` (session actor, materializer, registry, cross-feature tests) | 48.8k | `test_utils/` | 5.1k |
| `delegation/` | 14.8k | `api/` | 4.1k |
| `dotagents/` | 12.4k | `auth/` | 4.1k |
| `session/` | 12.9k | `scheduler/` | 3.6k |
| `middleware/` | 8.4k | `slash_commands/` | 2.9k |

About 129k lines are tests: 45.0k in files named `*_tests.rs`, `*_test.rs` or `tests.rs`, and 83.6k in inline `#[cfg(test)] mod` tails.

**Where the features meet.** Five places hold every feature at once:

- `agent/handle/mod.rs` `LocalAgentHandle`: 28 files contain an `impl LocalAgentHandle` block, with several hundred methods (404 functions at method indentation in the production part of those files; other `impl` blocks in the same files are counted too). Its fields cover mesh (10 of them behind `cfg(feature = "remote")`), OAuth, profiles, the scheduler, delegation, recipe downloads and the slash watcher. The name appears 117 times in `agent/handle`, 60 in `delegation`, 35 in `control`, 21 in `acp` and 21 in `elicitation.rs`.
- `agent/agent_config.rs` `AgentConfig`: 42 fields, among them `roster`, `skill_catalog`, `schedule_repository`, `knowledge_store`, `workspace_service`, `hooks`, `slash_command_registry`, `todo_store`, `pending_elicitations`. `middleware/factory.rs` `MiddlewareFactory::create` takes the whole struct.
- `agent/handle/ext.rs` `ext_method_handler`: one `match` over 71 literal method names plus two constant groups. `control/capabilities.rs` `get_capabilities` keeps a second, hand-written list of methods and notifications; 11 served methods are in the first and not the second.
- `agent/session_actor.rs` `SessionActor`: 60 `Message` impls and 84 gated sites.
- `acp/shared.rs`: 4.8k production lines, of which `AcpLiveEventTranslator` and the replay functions translate every event kind of every feature.

**The mesh is not a module.** 783 gated sites in 61 files. Outside `agent/remote/` the largest are `agent/session_actor.rs` (84), `session/provider.rs` (61), `agent/session_registry.rs` (59), `model_inventory.rs` (41), `scheduler/mod.rs` (36), `agent/handle/session_operation.rs` (34) and `api/sessions.rs` (29). `middleware/middleware_driver.rs` `Middleware` has a `cfg(feature = "remote")` method (`fallback_context_tokens`) and `supports_restricted_mesh`.

**Feature-to-feature references** (`crate::` path counts, tests included): `delegation` names `worktree` 73 times, `agent::remote` 32, `dotagents` 14, `hooks` 9, `skills` 6, `knowledge` 5; `dotagents` names `delegation` 7 and `skills` 6; `hooks` names `worktree` 9; `auth` names `model_inventory` 2. `slash_commands` and `skills` name almost only kernel-side modules. `crate::worktree` is a re-export of `querymt_agent_services::worktree`, a lower package. The scheduler and the mesh name each other: `scheduler/mod.rs` has 36 gated sites and takes a `PeerTurn` in three places, and `agent/remote/node_manager.rs` starts a scheduler (`get_or_start_scheduler`) and applies a peer's schedule changes (`PeerScheduleMutation`).

**Recipes sit in kernel files.** `add-model-recipes` had no feature package to use:

- `agent/session_actor.rs`: `apply_recipe_selection` and two branches of `apply_model_selection`, which call `querymt_recipes::document::parse_model_selector` and `RecipeService::default_recipe_for`.
- `session/provider.rs` `SessionProvider`: a `recipes` slot with `set_recipes`, `recipes()` and `recipe_provider_name`. `agent/agent_config_builder.rs` fills it from `RecipeService::from_environment`.
- `session/recipes.rs` (1.2k lines): `RecipeService`, `SelectError` and `reported_model_id`, which `agent/handle/core.rs` and `agent/session_actor.rs` call for the model id a session reports.
- `agent/handle/mod.rs`: the field `recipe_downloads`. `error.rs`: `AgentError::RecipeRejected`.
- `agent/handle/ext_recipes.rs` (seven `querymt/recipes/*` methods on `refact/agent-runtime-ext`, `querymt/recipes/trustProvider` among them) and `agent/recipe_downloads.rs` (the download task and the `querymt/recipes/downloadProgress` notification).

The model list and recipes call each other. `model_registry.rs` `add_recipes` asks the recipe service for entries and marks cached files with their default recipe; `agent/handle/ext_models.rs` reloads recipes and refreshes catalogs; a finished download and a changed catalog call `model_inventory.rs` `ModelInventory::invalidate_local`. `querymt-recipes` (`crates/recipes`, 3.8k lines) is a lower package with no agent dependency.

**What already works as a plug-in point:** `querymt_agent_services` `Tool`, `middleware/middleware_driver.rs` `Middleware` with `middleware/factory.rs` `MiddlewareFactory`, `profile_host.rs` `ProfileRuntimeHost`, `agent/session_mcp.rs` `SessionMcpAttachmentSource`, `agent/remote/transport.rs` `MeshTransport`.

**Checked against the code** (2026-12-09 at `a038a2099` and 2026-12-10 at `6e6b54e9a`, both on `refact/agent-runtime-ext`). Decisions D2 to D9 and D11 rest on these:

- **Delegation runs inside the turn loop.** `agent/execution/tool_calls.rs` `record_tool_side_effects` has a branch for `tool_name == "delegate"` of about 240 lines. It runs after the tool call, raises the pre-delegation hook, resolves the worktree isolation, records the delegation, rewrites the stored tool arguments and returns the wait. `agent/execution/turn.rs` `Turn` carries `suspended_delegations` and `suspended_recovery`, and `middleware/state.rs` `WaitReason` has one variant. `agent/execution/wait.rs` holds the any/all policy, parks the waits on a steer, reconciles them before each request and waits again at run end.
- **All waits of a turn share one receiver and one journal read.** `agent/execution/wait.rs` `transition_waiting_for_event` matches completion events on one broadcast receiver and marks its `DelegationRecovery` dirty when the receiver lags. `durable_wait_outcomes` reads the journal once for every awaited id. `recover_suspended` keeps the recovery across reconcile passes, so a read that is slower than one pass's budget finishes in a later one. The text for the model differs by policy (`format_wait_outcome` for any, `format_wait_all_item` and `format_wait_all_summary` for all).
- **A suspended wait is not restored after a restart.** A run with no live owner is closed as `interrupted` when its session is loaded (`session/run_reconcile.rs` `reconcile_orphaned_run`).
- **Snapshots and undo run on the prompt and tool path.** A prompt first calls `agent/undo.rs` `cleanup_revert_on_prompt`, which deletes the undone messages, prunes the journal and rewinds the todo list. The session actor takes the pre-turn snapshot from `AgentConfig::snapshot_backend`, and `agent/execution/tool_calls.rs` uses `agent/snapshots.rs` `SnapshotState` around every tool call that is not read-only. `Undo` and `Redo` are handled in the actor's mailbox and take the checkout mutation gate, which exists only for a managed checkout (`agent/session_materializer.rs` `materialize_session_actor`). The revert cleanup of a prompt runs in the detached run (`execute_prompt_inner_unboxed`), not in the mailbox, so the mailbox orders an undo against other messages and not against a running turn. Both are served to mesh peers with Full access (`agent/remote/remote_actor_impl.rs`), and `agent/remote/actor_ref.rs` has a remote arm for each.
- **Nothing adds text to the system prompt.** Skills add a session-bound tool (`agent/execution/turn.rs` `build_tool_set`) and a notice (`agent/execution/transitions.rs` `announce_skill_problems`). The roster listing is part of `agent/builtin_tools/delegate.rs` `DelegateTool::definition`. Repository knowledge is delivered by five functions of `agent/repository_delivery.rs` (`attach_policy`, `orientation_contexts`, `index_contexts`, `post_compaction_contexts`, `restore_state`), which run next to the hook stages and read what the hooks already contributed.
- **A restricted turn gets its tools from three features at once.** `agent/execution/tool_calls.rs` `restricted_mesh_tool` offers `shell`, a `read_tool` with a confined definition, and, when no workspace service exists, a `delegate` tool whose definition is rewritten to the local roster members that are not isolated.
- **Hooks are 15 typed stages with one caller each.** `hooks/engine.rs` has 15 `run_*` functions, each with a request and a result type. Ten serve the kernel. Five (`run_pre_delegation`, `run_delegation_start`, `run_post_delegation`, `run_delegation_failure`, `run_subagent_change`) serve delegation, which is why `delegation` names `hooks`.
- **The prompt hook and repository delivery are not symmetric.** In `agent/session_actor.rs` a restricted turn skips both `run_user_prompt_submit` and `orientation_contexts`. A hook that blocks returns before `orientation_contexts` runs. A hook error fails the prompt, and `orientation_contexts` is documented there as additive and fail-open. It takes the turn, the session's tool configuration and its working directory, none of which is a field of `UserPromptSubmitRequest`. `attach_policy` does not run where the `SessionStart` hook runs: it is called while a session is prepared, before its actor exists (`agent/session_materializer.rs` `prepare_new_session_with_workspace`, `create_pending_handoff_successor`), and the hook is raised in `finalize_session_with_index`, after registration.
- **Worktree placement is part of session preparation, and a fork is placed in steps.** `agent/session_materializer.rs` names the worktree service when it prepares a new, a loaded and a forked session (`prepare_new_session_with_workspace`, `resolve_new_session_workspace`, `resolve_existing_workspace`, `materialize_session_actor`), and a failure there fails the request. A fork is planned (`plan_fork_isolation`), copied in the session store with a durable pending intent, executed (`execute_fork_isolation`: allocate, bind the owner, mark the workspace failed if binding fails) and finalized (`finalize_fork_isolation`: working directory, intent completed, snapshot store linked, response metadata). `recover_pending_fork` finishes an interrupted one and is called from the worktree methods. A handoff successor follows the same pattern (`create_pending_handoff_successor`, `publish_handoff_successor`, `roll_back_handoff_successor`, `discard_pending_handoff_successor`). `supports_restricted_cold_resume` reads the hooks, the MCP servers and the workspace service to decide whether a peer may resume a stored session, and `agent/remote/node_manager.rs` asks it.
- **A process has more than one runtime.** Every local roster member is its own `LocalAgentHandle`, built by `delegation/member.rs` `build_local_member` from a `MemberBuildSpec` (its own skills, hooks, middleware and MCP servers) plus what `inherit_runtime` takes from the parent (snapshot policy, workspace service, repository knowledge) and the mesh. It is built through `AgentConfigBuilder::new`, which sets the recipe service on every `SessionProvider`, so a member has recipe selection today. Every profile is a full root, built by `crates/agent/src/profiles.rs` `build_profile_runtime` through `AgentBuilder::build` with a shared `AgentInfra`, and starts its own scheduler, which runs only when it holds the schedule lease of its storage (profiles over one `AgentInfra` share one storage, so only the first profile runs one). `delegation/root.rs` `build_root` builds a temporary handle only to call the closures of `AgentBuilder::middleware`.
- **One connection serves sessions of several runtimes.** There is one method table, on the handle a connection is bound to (`agent/handle/ext.rs` `handle_ext_method`). A handler finds the runtime that owns the session itself: `agent/handle/session_control.rs` `session_host` and `bound_session_handle` ask the profile host for the session's binding and return the profile's root or one of its delegates (`profile_host.rs` `ProfileRuntimeView::session_handle`), and `member_hosting_session` looks through the built members. The handle files that D3 keeps in the kernel call the profile host about twenty times (`session_binding`, `list_profiles`, `runtime_for_profile`, `active_profile_id`, `workspace_profiles`, `materialized_runtimes`, `forget_session_binding`). `ProfileRuntimeHost` has two methods behind `cfg(feature = "remote")`.
- **A session is published to a mesh that is joined later.** `agent/session_registry.rs` `SessionExports::set_mesh` publishes every registered session when a mesh is set and withdraws them when the mesh is replaced, and `publish_scope` publishes them to one scope that was joined later. Registration runs under the registry mutex. `SessionMaterializer` holds a mesh handle of its own and passes it to the actor (`with_mesh`), `PreparedSession::register_in_dht` says whether a session is exported, and `agent/remote/node_manager.rs` builds a `SessionMaterializer` of its own and resolves profile and delegate handles for a peer's fork.
- **Stop is not the reverse of start, and it does not wait.** `AgentBuilder::build` (`crates/agent/src/api/agent.rs`) starts the delegation listener, joins the mesh, starts the global slash-command watch, then the scheduler. `LocalAgentHandle::shutdown` (`agent/handle/core.rs`) awaits the delegation service and the members, then only requests the rest: `request_shutdown` on the scheduler, `clear_mesh`, and `AgentConfig::shutdown`.
- **The kernel uses part of `acp/` and `control/`.** `acp::protocol` is a re-export of `querymt_agent_core::protocol`. Kernel-list production code also uses `acp/client_bridge.rs`, `acp/cwd.rs`, the constants `QUERYMT_META_NAMESPACE` and `SESSION_LOAD_SNAPSHOT_RESPONSE_KEY` of `acp/shared.rs`, `control/notifications.rs` and `control/tool_inventory.rs`. `delegation/` uses `acp/trace_context.rs`. `session/load_snapshot.rs` calls `acp/shared.rs` `subagent_update_from_snapshot` and `delegate_tool_call_update`.
- **Two listed methods are served by the transport only.** `get_capabilities` lists the methods named by `control/elicitation_recovery.rs` `ELICITATION_RECOVERY_LIST_PENDING_METHOD` and `ELICITATION_RECOVERY_ATTACH_METHOD`. Only the dispatcher in `acp/shared.rs` serves them, with per-connection state; `SendAgent::ext_method` answers them with `-32601`. The same dispatcher hard-codes which methods are session-scoped (`querymt_session_id_from_request`) and which attach the session first (`attach_before_querymt_ext_method`).
- **`AgentError` is the wire error of mesh session replies** (`agent/remote/remote_actor_impl.rs`), so renaming a variant changes the mesh wire.
- **Two `as_any` escape hatches.** `SendAgent` has one production implementor and an `as_any` that about 14 production sites use to get the concrete handle back. `querymt_agent_services` `ToolContext` has an `as_any` that no production code downcasts, and per-feature getters next to it (`workspace_service`, `knowledge_store`, `repository_knowledge`, `workspace_query_bridge`, `owner_host` among them).

**Measured cost** (2026-12-04, `refact/agent-runtime` task 1.1, `rustc 1.100.0`, aarch64-apple-darwin, 48 GB): `cargo t-runtime --no-run` after a one-line edit takes 19 to 21 s with a peak of 5.6 to 6.6 GB and one process at 4.7 to 5.0 GB; `cargo cl-runtime` 8 to 10 s and 3.5 to 4.0 GB; a first build in a fresh worktree 232 s and 8.1 GB. The `--lib --tests` aliases and `scripts/measure-agent-edit-loop.sh` from that work are already on this branch.

**Constraints:**
- Rust has no stable ABI, and the provider plugin ABI in `crates/querymt/src/plugin/` (`native_abi.rs`, `native_export.rs`, `host/native.rs`) costs about 3k lines for one narrow interface. Extensions are therefore linked statically.
- `agent/remote/remote_actor_impl.rs` implements `kameo::remote::RemoteActor` and `RemoteMessage<M>` for `SessionActor`. The orphan rule ties those impls to the package that defines the actor.
- The user does not need compatibility with older mesh nodes or older Rust paths.

## Goals / Non-Goals

**Goals:**
- A kernel that compiles and tests without any feature package, with at most 25k production lines.
- Every feature in its own package, with its tests, depending on the kernel and at most on the features it really builds on.
- Feature packages are siblings: an edit in one rebuilds that package and the composition root, not the other features.
- A feature that uses the existing contribution shapes needs no edit in the kernel's turn loop, session actor or registry. It still edits the packages that hold shared contracts: its configuration section in `querymt-agent-config`, a capability flag or event kind in `querymt-agent-protocol-types`, the translation of a new event kind in `querymt-agent-acp`, and its line in the composition root. A new port is a kernel edit, shown by the committed public-item list (D15).
- The kernel's extension API is written, documented and compiled before any feature moves behind it (phase 2).
- Each phase lands on its own with all tests passing and recorded measurements.
- One leaf feature is a package of its own, measured and reviewed, before the gateway and the turn-loop seams are built (D14, tasks 3.9 to 3.13).

**Non-Goals:**
- A stable, versioned extension API for third parties. The contract is internal to this workspace and may change with its users.
- Parallelism inside one package's compile. The gain is smaller units and sibling packages.
- Fewer total lines. Code moves; only dead paths named in the proposal are deleted.

## Decisions

### D1. A star of packages around a kernel

```mermaid
flowchart BT
  lower[querymt-agent-core, -services, -sqlite, -index, -knowledge,<br/>-protocol-types, querymt, querymt-remote, querymt-utils]
  config[querymt-agent-config]
  kernel[querymt-agent-kernel]
  testkit[querymt-agent-testkit]
  subgraph ext[feature packages]
    mesh[querymt-agent-mesh]
    worktree[querymt-agent-worktree]
    delegation[querymt-agent-delegation]
    skills[querymt-agent-skills]
    dotagents[querymt-agent-dotagents]
    hooks[querymt-agent-hooks]
    scheduler[querymt-agent-scheduler]
    providers[querymt-agent-providers]
    mw[querymt-agent-middleware]
    acp[querymt-agent-acp]
  end
  root[querymt-agent<br/>composition root]
  config --> lower
  kernel --> config
  testkit --> kernel
  ext --> kernel
  dotagents --> delegation
  dotagents --> skills
  root --> ext
  ext -. dev .-> testkit
```

| Package | Directory | Contents today (under `crates/agent-runtime/src`) | Lines today |
|---|---|---|---|
| `querymt-agent-config` | `crates/agent-config` | `config/`, `template.rs` | 9.4k |
| `querymt-agent-kernel` | `crates/agent-kernel` | `agent/execution/`, `agent/{session_actor,session_registry,session_materializer,messages,core,agent_config,agent_config_builder,turn_control,tools,utils,objective,event_chunk,mcp,mcp_skills,mcp_server_set,mcp_server_change,session_mcp,session_tool_inventory,load_telemetry,protocol,undo,snapshots,local_session,local_endpoint}.rs` (`local_endpoint.rs`: the `SessionEndpoint` implementation of `LocalSession`, task 5.4; `mcp_skills.rs`: the MCP skill discovery of the skills row, task 7.4a, deviations.md DEV-114), `agent/undo_tests.rs`, the cases of `agent/undo_integration_tests.rs` that use no other feature, `agent/builtin_tools/` (except `delegate.rs`, `route_delegation_to_peer.rs`, `use_remote_provider.rs`), `session/` (except `recipes.rs`), `middleware/{middleware_driver,driver,factory,state,assembly,error,flow}`, `elicitation.rs`, `error.rs`, `send_agent.rs`, `chat_session.rs`, `acp/{client_bridge,cwd,trace_context}.rs`, `control/tool_inventory.rs`, `control/delegate_models.rs` (task 11.2), the kernel part of `control/notifications.rs`, the constant `QUERYMT_META_NAMESPACE` of `acp/shared.rs` (`SESSION_LOAD_SNAPSHOT_RESPONSE_KEY` and the notification names went below the kernel to `querymt-agent-protocol-types` `names.rs` in task 11.2), the kernel half of `agent/handle/` (D3), the new module `extension/` (D2), and `lib.rs`, `agent/file_proxy.rs` (the confined read), `control/{mod,capabilities}.rs` (on the kernel file list by deviations.md DEV-125, user decision (c)) | about 81k with tests before the cuts; target 25k production |
| `querymt-agent-testkit` | `crates/agent-testkit` | `test_utils/`, the `test-support` fixtures `control/{capabilities_fixtures,capabilities_ownership}.rs` (deviations.md DEV-125) | 5.0k |
| `querymt-agent-mesh` | `crates/agent-mesh` | `agent/remote/`, `agent/handle/{remote_connect,remote_mesh,remote_nodes,remote_sessions,remote_session_load,ext_mesh,ext_remote}.rs` (`remote_session_load.rs`: the remote-session load and reattachment code that was in `agent/handle/model_registry.rs`, task 5.4), `control/{mesh,remote}.rs`, `api/mesh/`, the mesh halves of `agent/session_registry.rs`, `model_inventory.rs`, `scheduler/mod.rs`, `session/provider.rs`, the two routing tools | about 35k |
| `querymt-agent-worktree` | `crates/agent-worktree` | `agent/handle/ext_worktree_ops.rs`, the worktree half of `agent/session_materializer.rs` (placement, fork isolation, handoff successors). The workspace service itself is already below the kernel, in `querymt_agent_services::worktree` | about 4k |
| `querymt-agent-delegation` | `crates/agent-delegation` | `delegation/`, `agent/builtin_tools/delegate.rs`, `agent/handle/{delegation_hold,roster_changes,ext_roster}.rs`, `agent/delegation_loop_tests.rs`, the delegation half of `agent/execution/wait.rs`, the `delegate` branches of `agent/execution/tool_calls.rs` `record_tool_side_effects` and `restricted_mesh_tool` | about 20k |
| `querymt-agent-skills` | `crates/agent-skills` | `skills/` except the MCP skill discovery of `skills/mcp.rs` (`McpSkill`, `discover_server_skills`, `discover_with_timeout`, `is_skill_server`, `server_name_is_eligible`, `filter_listed_skills`, `sanitize_description`, the constants they use and their tests), which becomes kernel MCP code, placed with the kernel's MCP files and not under a module named `skills` (deviations.md DEV-80, user decision (C)); the MCP skill loaders (`load_mcp_skill`, `load_mcp_file`, `read_uri_bytes`) stay in skills and read the kernel's `McpSkill`. `slash_commands/` (its built-ins and catalog descriptor are in `querymt-agent-core`, see below), `agent/slash_reload.rs` | 10.9k |
| `querymt-agent-dotagents` | `crates/agent-dotagents` | `dotagents/` | 12.4k |
| `querymt-agent-hooks` | `crates/agent-hooks` | `hooks/` | 5.8k |
| `querymt-agent-scheduler` | `crates/agent-scheduler` | `scheduler/`, `control/schedules.rs`, `agent/handle/{scheduler,ext_schedules}.rs` | 4.4k |
| `querymt-agent-providers` | `crates/agent-providers` | `auth/` (without `mcp_auth.rs`, which stays a kernel file: deviations.md DEV-131 (A)), `model_inventory.rs`, `model_registry.rs`, `agent/handle/{ext_auth,ext_models}.rs` (`model_registry.rs` was a file of its own in the runtime root), and the recipe files `session/recipes.rs`, `agent/recipe_downloads.rs`, `agent/handle/ext_recipes.rs`. As built (task 8.7): `crates/agent-providers/src/` has `lib.rs` (the former `ext_providers.rs`: `extensions()`, `ProvidersMember`), `auth/`, `ext_auth.rs`, `ext_models.rs`, `ext_recipes.rs`, `model_inventory.rs`, `model_registry.rs`, `recipe_downloads.rs`, `recipes.rs` and `recipes/`; kernel lines (production, counted by the check) 47,902 before and 47,901 after: the files that left were not counted, so no counted line leaves; the move adds two public items, `SessionProvider::{provider_resolver, catalog_listing_config}`, and the public-item list is 2,250 (five modules left) | about 11.9k |
| `querymt-agent-middleware` | `crates/agent-middleware` | `middleware/{builtin,output_limit,dedup_check,parallel_edit_guard,context,modes,limits,presets}.rs` and their tests (moved by `git mv`, task 8.8); `MiddlewareBuilderExt` carries the `with_limits`, `with_context_management` and `with_agent_mode_middleware` helpers of `AgentConfigBuilder` | about 6k |
| `querymt-agent-acp` | `crates/agent-acp` | `acp/` without the files and constants the kernel row names, `control/elicitation_recovery.rs` | about 22k |
| `querymt-agent` (existing) | `crates/agent` | gains `api/` (except `api/mesh/`), `profile_host.rs`, `agent/handle/{ext_profiles,ext_plugins}.rs`, the `Profiles` extension and `ProfileSessionHost` of `agent/handle/ext_methods.rs` (deviations.md DEV-125), `plugin_update.rs`, `knowledge/`, `agent/repository_delivery.rs`, cross-feature tests | about 9k added |

Nine sets of definitions move below the kernel, because packages that may not depend on each other share them:

| Definitions | From | To |
|---|---|---|
| `CapabilitiesInfo`, `ControlFeatureInfo`, `ControlTransportInfo`, `ControlAgentInfo`, `ElicitationRecoveryCapability` | `control/capabilities.rs`, `control/elicitation_recovery.rs` | `querymt-agent-protocol-types`, which `scripts/generate-types.sh` already reads (D4) |
| `TypeMap`, `Stage`, the object-safe stage raiser | new (D2) | `querymt-agent-core`, so that `querymt-agent-services` can use them |
| the request and result types of the five delegation stages, with `UpdatedDelegation` | `hooks/engine.rs` | `querymt-agent-services`, next to `control::delegation_notifications` (D6) |
| `AfterCallCx`, `WaitTicket`, `Waiter`, `WaitSet` | new (D6) | `querymt-agent-services`, next to `Tool`, which gets the method that uses them |
| `MemberBuildSpec` | `delegation/member.rs` | `querymt-agent-config` (D3) |
| `OriginId`, `TurnPolicy` | `extension/turn_principal.rs` (task 3.9) | `querymt-agent-core` (`turn_policy.rs`), re-exported from the kernel's `extension`, because `AfterCallCx` in `querymt-agent-services` names them (D6, task 5.1, deviations.md DEV-39) |
| `DotagentsSubAgentPlan`, `DotagentsSubAgentPlans`, `DotagentsLlmOverlay` (data, `get`, `is_empty`, `apply_to`) | `dotagents/subagent.rs`, `dotagents/adapters.rs` (steering step 4, cheap type moves; the move that task 8.3 names) | `querymt-agent-config` (`config/dotagents_plan.rs`, re-exported from `dotagents`), because delegation reads plans and may not depend on dotagents; building plans from a manifest stays in dotagents as the free function `plans_from_manifest` |
| `shell_command`, `shell_program_and_flag` | `hooks/runner.rs` (steering step 4) | `querymt-agent-services` `process.rs`, because `template.rs` (config) runs `[agent.vars]` commands through them and config may not depend on hooks |
| the built-in commands `/compact` and `/worktree` (`Builtin`, `Submission`, `BuiltinError`, `BuiltinInvocation`, `BuiltinHost`, `WORKTREE_SUBCOMMANDS`) and the catalog descriptor (`AcceptedSubmission`, `Subcommand`, `descriptor_meta`, `ArgumentsNeed`); `client_prompt_id_from_meta` | `slash_commands/builtin.rs` (`git mv`), `slash_commands/acp.rs`, `slash_commands/types.rs` (steering step 4, user decision (D) on DEV-65) | `querymt-agent-core` `slash/builtin.rs` and `slash/descriptor.rs`, and `meta.rs` for `client_prompt_id_from_meta`, because the kernel (prompt, queue, steering and scheduled submissions), the worktree package (`/worktree`) and skills (reserved names, the catalog of user commands) parse or advertise them and none of the three may depend on another. `impl From<InputDelivery> for Submission` stays in the kernel next to `InputDelivery` (`agent/turn_control.rs`). The skills package keeps discovery, the registry, expansion and its own `SlashCommandSource` (where a command file was found; not the wire `events::SlashCommandSource`) and re-exports `builtin`, the three descriptor items and `ArgumentsNeed` under their `slash_commands` paths |

**Decisions of 2026-12-17 (tasks 11.1 and 11.2, deviations.md DEV-58, DEV-59; the open groups decided by the user on 2026-12-16, tasks 11.4 to 11.6).** The reference checker is `scripts/arch-boundary.py` (resolved references from SCIP indexes, the file-to-package map of this table in `PACKAGE_RULES`). Cuts of the mesh's and the scheduler's references into other features, by group:

| Group | Decision | Where it lives now |
|---|---|---|
| session list rows (`SessionSummary`, `SessionGroup`, `RemoteSessionConnectionState`) | plain wire data moves down | `querymt-agent-protocol-types` `session/listing.rs`; the conversions from the stored rows are `From` impls in `querymt-agent-core` `session/projection.rs` (orphan rule) |
| ACP list page types (`AcpSessionListPage`, `AcpSessionListError`, `AcpSessionSource`) and `insert_acp_lifecycle_meta`, `normalize_group_cwd` | kernel data and two pure functions that `EndpointResolver` and the mesh's listing share | kernel `session/acp_listing.rs`; `api::sessions` re-exports them |
| `control/delegate_models.rs` | the wire types that `EndpointResolver` names are kernel data, so the file is a kernel file (the delegation row above loses it); it used only re-exports of `querymt-agent-core` | kernel |
| `acp/shared.rs` constants | notification names and `SESSION_LOAD_SNAPSHOT_RESPONSE_KEY` are plain strings that kernel, features and the translation share | `querymt-agent-protocol-types` `names.rs`; `QUERYMT_META_NAMESPACE` stays in `querymt-agent-core` `meta` |
| model inventory, model registry, account types | **decided (DEV-59 (d), d2; task 11.4, pending)**: `ModelEntry`, `ProviderAccountStatus`, `ProviderAccountState` move to `querymt-agent-protocol-types` (or `querymt-agent-core`); `ModelInventory` and `ModelRegistry` stay in the providers row; the mesh reaches the local inventory through one new kernel port provided by the in-place models extension (recorded in D2 and D6 when 11.4 implements it), not through `LocalAgentHandle::model_inventory()` | until 11.4: `querymt-agent-runtime`, mesh -> providers 70 references in production code |
| roster types | **decided (DEV-59 (e), e1; task 11.5, done)**: `AgentId`, `AgentInfo`, `RemoteMember`, `MemberOrigin`, `MemberLocation` and `RosterError` (the `Error` of `AgentId`'s `TryFrom`, DEV-61 accepted) are in `querymt-agent-core` `delegation/roster.rs`, with `CapabilityRequirement` moved down to `delegation/capability.rs` (`querymt-agent-services` re-exports it, its tools use it). *Home and reason:* core is below services, so `AgentInfo.required_capabilities` resolves with one move; the services package holds tools and would have made the scheduler and the mesh name a tools package for plain roster data; core already holds `delegation::model_overrides`, the same kind of plain delegation data. The runtime keeps `pub use` lines in `delegation/roster.rs` and `delegation/mod.rs` for its own paths, the facade and `querymt-agent-py`; the mesh and the scheduler import from core. `Member` and `MemberAgent` stay in delegation and leave the mesh's production code (`remote_members_from_config` returns plain data, `querymt-agent` wraps it); the `config.roster()` / `set_member_mesh` calls of the mesh's `handle/remote_mesh.rs` stay until tasks 7.8 and 7.9 | until 11.5: mesh -> delegation 62; the scheduler's 6 are in its `cfg(test)` module `unit_tests` (a test `EndpointResolver`), none in production |
| `profile_host` | **decided (DEV-59 (f), f1; task 11.6, pending)**: the composition root owns it (task 9.6) and 7.9 cuts the mesh's calls; until then the references of the mesh's `node_manager.rs` (into `profile_host.rs` and `agent/handle/ext_profiles.rs`) are one named exception of `scripts/arch-boundary.py`, pinned at 25 and only lowered, with no new call | mesh -> root 25 |
| `slash_commands` | test code only (the test module of `remote_connect.rs`), moves with the test (task 8.9) | none in production |

`control/notifications.rs` is split by owner in task 9.2: what kernel files call stays in the kernel, the rest goes to the package of its feature.

Rules:
- **A feature package depends on the kernel and on the lower packages. A feature-to-feature dependency is allowed only where the diagram shows it**: dotagents turns agent files into roster members and skills. A new edge is a design change. There is no `delegation --> worktree` edge (deviations.md DEV-83, user decision (E) and "DELEG EDGE", 2026-12-18): delegation's one use of the worktree package's files was `HandoffHost::announce_handoff`, which is kernel steps (the hosting runtime's config, a persisted event, the stream's retirement); it is now the kernel call `LocalAgentHandle::announce_ownership_transfer` in `agent/handle/session_control.rs`, and delegation and worktree build in parallel. A helper that turns a preallocated binding into a `Placement` (task 8.11) must not bring the edge back: it goes in `querymt-agent-services` or the kernel, not in the worktree package.
- **Test-only edge: `delegation` -> `middleware` (deviations.md DEV-160, the user's answer U1).** `querymt-agent-delegation` has a *dev-dependency* on `querymt-agent-middleware` (on `test_only_edges` of `scripts/agent-kernel-allowance.json`, not `allowed_edges`), so that delegation's own `cfg(test)` tests build roots and members with the real table. A `[dependencies]` entry for the pair still fails the kernel check, and the scan of delegation's production code for middleware items still runs (both shown failing on a throwaway entry, task 8.8). There is no edge the other way: the middleware package does not depend on delegation, dev-dependencies included. The fixtures that `crates/agent` uses (`root_fixtures` `root_over*` and `unstarted_root_over_parts_with_stages`, `member::{parent_for_tests, build_member_for_tests}`) take the table and the member installer as parameters (`MiddlewareParts`), so production and test-support code of delegation name no middleware item. The ten tests that need the edge, unchanged: the nine of `root_middleware_tests.rs` and `member_tests.rs` `invalid_member_middleware_fails_with_the_assembly_error_alone`; the other callers of the fixtures (`root_tests.rs`, `roster_ext_tests.rs`, `member_tests.rs` `repository_knowledge`) pass the real table through `real_middleware()` of `root_middleware_tests.rs` (a test file, so the SCIP production check sees no delegation -> middleware reference). `delegate.rs`, `wait_turn_tests.rs` and `delegation_loop_tests.rs` need neither the package nor a stand-in: they name no package item (the words in them are a tool argument `context`, the kernel's `AgentMode`, and comments).
- **The mesh depends on no other feature, and no other feature depends on the mesh.** Delegation to a peer, peer schedules and remote models reach the mesh through kernel traits (D6, D9). The mesh reaches the scheduler the same way: a peer's schedule change goes through the kernel port `ScheduleControl`, which the scheduler provides, and the scheduler is started by its own extension, not by the node manager (D14, task 3.10). While the mesh is still in place, these seams are built before its files move (deviations.md DEV-52, user decision (c)): task 6.2 cuts delegation's peer paths and contributes the two routing tools from the mesh, task 6.3 cuts the rest (the in-place mesh extensions as an `ExtensionFactory`, the remote session history, the profile host's mesh setter, `model_registry.rs`, `acp/shared.rs`, the `impl` blocks of mesh files on kernel types) and widens the kernel check's mesh reference count to every runtime file that is not a mesh file, and only then does task 6.4 move the files. **One test-only edge (task 8.7, deviations.md DEV-135):** `querymt-agent-mesh` has `querymt-agent-providers` (features `test-support`, `oauth`, `plugin-loaders`) as a **dev-dependency only**, for seven tests that build a runtime with the real model inventory: `handle/ext_mesh.rs` `catalog_tests` (three tests), `access/account_usage.rs` (one), `control/mesh.rs` (two) and `model_source.rs` `invalidation_bypasses_completed_and_in_flight_refreshes`; `handle_with_mesh_and_models` stays `cfg(test)`. The edge is not in `allowed_edges`: `scripts/agent-kernel-allowance.json` lists it under `test_only_edges`, the check accepts it only as a dev-dependency (a `[dependencies]` or `[build-dependencies]` entry for the pair fails), and the reference scan of the mesh's production code for providers items still runs (`#[cfg(test)]` items and test modules are not scanned). The providers package does not depend on the mesh, dev-dependencies included; a providers test that needs the mesh moves to `crates/agent/tests/it`.
- **Snapshots and undo stay in the kernel.** The prompt path, every tool call and two actor messages use them, and peers can ask for an undo (Context). The worktree package decides where a session lives and serves the worktree methods; it does not own the snapshot backend, the snapshot policy or undo.
- **`querymt-agent-acp` depends on no feature.** It gets methods and notifications from the router (D4) and translates events by matching `AgentEventKind`, a closed enum of `querymt-agent-protocol-types` (D11). It is itself an extension: it registers the methods that only a transport can serve.
- **Delegation loses the edges it has today and D1 does not show.** Its uses of `skills`, of `knowledge` and of a member's worktree settings go through `MemberInstaller` (D3); a member's snapshot settings are kernel settings that `derive_member` copies. Its use of `hooks` goes through stages (D6). Its use of `dotagents` plan types ends when those types are in `querymt-agent-config` (task 8.3), which also removes the cycle with the `dotagents` to `delegation` edge. Its use of `acp/trace_context.rs` ends when that file is in the kernel.
- **Recipes live in `querymt-agent-providers`, and only that package depends on `querymt-recipes`.** The kernel has no path to `querymt-recipes`; recipe selection reaches a session through the `ModelSelection` port (D6).
- **Temporary until task 9.6: one providers -> root reference** (deviations.md DEV-145, user decision (b)). D1 has no providers -> root edge. The OAuth service's `auth/service/mcp.rs` asks `ProfileRuntimeHost::mcp_servers` of `profile_host.rs` once (a root file by `scripts/arch-boundary.py`). Until 9.6 moves `profile_host.rs`, that file pair is one named exception of `scripts/arch-boundary.py` (`providers auth/service/mcp.rs -> profile host`), pinned at 1 and only lowered. 9.6 removes the exception, and its Verify includes `--expect-zero 'providers->root'`.
- **MCP connections and compaction stay in the kernel** (proposal, Non-goals).

**Why a star:** `split-agent-runtime-crate` D1 states that in its chain "no pair of the four is independent, so nothing here compiles in parallel from scratch", and it keeps handle, delegation, mesh, ACP and control in one top package. The references between features counted above are few and one-directional once the handle and `AgentConfig` no longer carry them, so siblings are reachable.

**Alternatives considered:**
- *The four-package chain.* Rejected: it shrinks the compile unit and keeps the structure that makes the code hard to change.
- *Dynamic libraries or wasm components per feature.* Rejected: extensions exchange actor references, `Arc<dyn …>` and futures on one tokio runtime. An ABI over that is larger than the code it would separate.
- *One feature package for everything outside the kernel.* Rejected: it reproduces today's crate one level up.
- *A package of its own for recipes, `querymt-agent-recipes`.* Rejected: the model list and recipes call each other (Context), so it needs an edge to the providers package and a second seam back for marking cached files. `add-model-recipes` groups 14 and 15 add more calls in both directions (recipes listed per provider type, pinned artifacts registered as providers).

### D2. The extension contract

An extension is a value built by the composition root from its configuration section. It installs its contributions once, before any session exists. Every contribution has one of four shapes:

| Shape | What it is | Used for |
|---|---|---|
| Call | a name with exactly one handler | extension methods and notifications (D4) |
| Port | a kernel trait that the kernel, or a feature, asks at run time. A single port has at most one provider; a list port has its providers in contribution order | single: `SessionPlacement`, `ModelSelection`, `ProviderRoute`, `PromptExpansion` (D6), `EndpointResolver` (D9), `ScheduleControl` (D14), `ProfileHost` (D3; a new seam, deviations.md DEV-119). Lists: `SessionTools`, `CommandCatalog`, `ModelSource` (D6), `MemberInstaller`, `SessionHost`, the member-runtimes list (D3, deviations.md DEV-91), `SessionObserver` (D8) |
| Stage | a typed event raised at a fixed point. Its handlers run in two phases, decide then enrich, and each sees the outcome so far | the hook stages and repository knowledge delivery (D6) |
| Existing | `Tool` and `MiddlewareFactory`, registered as today. `Tool` gains two methods with defaults (D6) | tools, what a tool sets off after its call, and turn middleware |

```rust
#[async_trait]
pub trait Extension: Send + Sync + 'static {
    fn id(&self) -> ExtensionId;
    /// What must be running before this extension starts (see Lifecycle).
    fn after(&self) -> Vec<After> { Vec::new() }   // After::Extension(id) | After::Port(PortId)
    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError>;
    async fn start(&self, rt: &WeakAgentRuntime) -> Result<(), ExtensionError> { Ok(()) }
    async fn stop(&self) -> Result<(), ExtensionError> { Ok(()) }
}

// Ports. One kernel struct with a named, private field per port and typed accessors.
pub struct Ports { /* session_placement: Option<Arc<dyn SessionPlacement>>, model_sources: Vec<Arc<dyn ModelSource>>, … */ }

b.ports().session_placement(worktree.clone())?;   // single: a second provider is an error naming both
b.ports().model_source(mesh.clone());             // list: appended in contribution order
b.require(PortId::EndpointResolver);              // checked when the runtime is built
rt.ports().session_placement()                    // Option<&Arc<dyn SessionPlacement>>
rt.ports().model_sources()                        // &[Arc<dyn ModelSource>]

// Stages. `Stage`, `StageOutcome`, `StageError` and the object-safe raiser are in querymt-agent-core.
pub trait Stage: Send + 'static {
    type Outcome: StageOutcome;
    const NAME: &'static str;
}
pub trait StageOutcome: Default + Send {
    /// True when the outcome so far stops the action the stage announces.
    fn blocks(&self) -> bool { false }
}
pub enum Phase { Decide, Enrich }
#[async_trait]
pub trait Handles<S: Stage>: Send + Sync {
    fn phase(&self) -> Phase { Phase::Decide }
    async fn handle(&self, cx: &StageCx<'_>, stage: &S, out: &mut S::Outcome) -> Result<(), StageError>;
}
b.handler::<PreToolUse>(hooks.clone());
let out = rt.raise(cx, PreToolUse { /* fields */ }).await?;  // no handler: S::Outcome::default()
```

The signatures above were compiled in phase 2 (tasks 2.1 to 2.5, `crates/agent-runtime/src/extension/`, `crates/agent-runtime/src/agent/local_session.rs`, `querymt-agent-core` `stage.rs` and `type_map.rs`, `querymt-agent-services` `tools/`). Where the code differs from the sketches in D2 to D7, the code is the contract; the differences are:

- **Stage.** `Stage: Send + Sync + 'static` (a handler future holds `&S`), `StageOutcome: Default + Send + 'static` (the erased outcome is downcast). `StageRaiser::raise_erased` answers `Option<Box<dyn Any + Send>>`; `None` is "no handler", and the typed `raise` on `dyn StageRaiser` then gives `S::Outcome::default()`. `StageCx` implements `StageRaiser`. `StageError` is `Handler { stage, source }` or `Internal { stage, message }`.
- **Builder.** `AgentRuntimeBuilder::extension(Arc<dyn Extension>) -> Result<&mut Self, InstallError>` installs one extension and reports a clash found during its `install`; `build() -> Result<InstalledExtensions, InstallError>` checks `require` and the lifecycle order; the runtime takes the result once with `install_extensions`, then `start_extensions(self: &Arc<Self>)`, and `shutdown` calls `stop_extensions` first. `stop_deadline` and `shutdown_cap` are set on the builder. `InstallError` also has `DuplicateExtension`, `AlreadyInstalled` and `Failed`. After an `extension()` call failed, part of that extension's contributions may be registered, so `build()` refuses with `Failed` naming it.
- **Methods.** `b.method::<M, E, F>(&ext, handler)` takes the extension `Arc` explicitly (the sketch left it implicit); `Method::Params` is also `'static`; `Method::invalid_params(serde_json::Error) -> Error` has a default that gives the router's answer (D4, deviations.md DEV-11); the handler bound is the trait `MethodHandler<'a, E, P, R>`, implemented for every `async fn(&E, CallCx<'_>, P) -> Result<R, Error>` whose future is `Send`. A duplicate is reported by `extension()` (or `build()`), not by the chained call. The runtime serves a call with `call_extension_method(name, &RawValue, &TypeMap)`, lists with `listed_extension_methods()` and `listed_extension_notifications()`, and tells a transport where the session is with `extension_method_scope`. A notification listed only in some states is registered with `b.notification_when::<N>(pred)`; the report contribution is `b.report(|parts: &mut ReportParts, rt| …)` (`extension/report.rs`), and the runtime reads the contributions with `extension_report()` (task 3.4, deviations.md DEV-17).
- **Lifecycle.** `After::Extension(id)` of an extension that is not composed adds no constraint, like an unprovided port. Stop tasks are spawned and, at the deadline, the join handle is dropped (the task runs on). The stop sequence itself runs in a task of its own, and start progress is kept in the lifecycle state, so a dropped `start` or `shutdown` future leaves no started extension unasked and starts none twice. Warnings are `tracing::warn!`.
- **Ports.** `SessionPlacement` answers `Result<Option<Placement>, Error>` (`None`: the session lives where it was asked for; the refusal is the ACP `Error`), `plan_fork` returns an opaque `ForkPlan`, and `release(&Placement, &Error)` takes the placement back. `ModelSelection::select(&ModelSelectionRequest) -> SelectionAnswer` and `owns(&str)`. `ModelSource` in its wide form (task 6.1, D6): `epoch`, `withdrawals`, `force_refresh` and `refresh(RefreshBudget) -> Option<SourceRefresh>`. `LocalModels` (task 11.4, D6), the other direction, six members: `local_snapshot_entries_blocking`, `ensure_local_refresh`, `subscribe_updates`, `invalidate_remote`, `provider_accounts` and, from task 8.7, `models_or_refresh` (caller: the delegate-model check of the profile code, `querymt-agent`, today `agent/handle/ext_profiles.rs`; deviations.md DEV-133); it is not in `Ports`: the models extension hands it out as `Arc<dyn LocalModels>` through `LocalAgentHandle::local_models()`. A model source is registered only through the `model_source` list port: `install_extensions` adds each source of the installed list to the runtime's inventory, in list order (deviations.md DEV-64). `ProviderRoute` (task 5.2, deviations.md DEV-41, DEV-42) has `is_local_node`, `has_mesh`, `fallback_enabled`, `build_on_node`, `fallback` and, from task 6.1, `release_session_streams(session_id)` (a stopped session's hosted-stream receivers end with it; default: nothing) and `stored_principal(host, peer)`, which `TurnAuthority::from_stored_origin` asks for the principal of a peer origin that a schedule or a delegation stored (the route is the one port every `SessionProvider` already carries to the mesh); `SessionProvider` keeps it in a slot shared by its clones, because the provider is built before the runtime, with the mesh's state stored by type beside it (`extension_state`, like per-session state, D7). The mesh installs the route on its first `mesh_state()` call (`Mesh::new` of every runtime, `set_mesh`) and also registers it with `b.ports().provider_route` for the single-role claim; the kernel reads the slot. The principal keeps the provider's mesh state from `admit_session` and reads the mesh in `wrap_provider`. `SessionTools::{bind, offered}` are synchronous and take a `&SessionToolsCx` (D6), not a `&LocalSession` (deviations.md DEV-78, user decision (A): the turn holds no `LocalSession`, and `build_tool_set` is synchronous with callers that have no actor). `MemberInstaller::install_member` takes the member specification as an opaque `&(dyn Any + Send + Sync)` until `MemberBuildSpec` moves to `querymt-agent-config` (task 7.8). `SessionHost` is as sketched, with `HostedSession { runtime, profile_id, agent_id }`. `EndpointResolver` (task 5.4, deviations.md DEV-45, DEV-46) has `mesh_active`, `mesh_changes`, `local_node_id`, `installed`, `connect_for_operation`, `replace_failed`, `reattach_from_bookmark`, `load_remote_session` (the `session/load` of a bookmarked session), `create_remote_schedule`, `remote_schedules` and `apply_remote_schedule`, from task 6.1 the members `remote_lifecycle`, `patch_remote_lifecycle`, `fork_remote_session`, `resume_remote_session`, `stop_remote_session` and `lock_for_delete` (it returns a `DeleteHold`: `remove` the registry entry under the lock and keep its attachment, `release` the connect gate, `finish` the cleanup; DEV-51), and from task 5.5 the listing members `list_remote_acp` (the ACP `session/list`: the kernel passes the request's filters as `AcpRemoteQuery` and its local page as a future, the mesh reads the nodes the request names and owns the `remote:` cursor), `remote_lifecycles`, `merge_remote_bookmarks` and `merge_remote_live` (the remote rows of the session browser); the members that act take `&LocalAgentHandle` (the runtime owns the registry, the stores and the connect coordinator the provider works on), and the connect result and its typed error are kernel types in `extension/endpoint_connect.rs`. The kernel reaches remote-session reattachment and loading only through these members; the protocol behind them (handoff, snapshot, journal replay) is mesh code. `SessionEndpoint` (D9, DEV-44) reaches the local session with `local() -> Option<&LocalSession>`, a typed accessor in the manner of `SendAgent::local` (D3), not a downcast; `remote_actor() -> Option<RemoteActorKey>` is a plain value (peer, actor id, node id) that session operations compare to tell a replaced attachment from the failed one; `prompt_with_authority` is a crate-private free function over the trait, because `TurnAuthority` is crate-private (DEV-43). `ScheduleControl` (task 3.10, deviations.md DEV-21) has `available()` (starts the scheduler when none runs), `list(session)`, `add(origin, schedule)` and `apply(origin: Option<Arc<dyn TurnPrincipal>>, ScheduleAction, id)`, with `pause`, `resume`, `trigger` and `delete` as default methods over `apply`; `None` is a change without a principal (the node manager's messages that are not peer requests), checked as before; `ScheduleAction` is a kernel type. **Delegation's peer paths (task 6.2, deviations.md DEV-53).** `EndpointResolver` has three more members for them: `open_delegation_session(runtime, &RemoteMember, cwd)`, `set_member_session_lifecycle(runtime, &RemoteMember, session_id, patch)` and `parse_provider_node(&str) -> Result<String, String>` (the check of a delegate model override's node, with the failure text delegation reports). `RemoteMember` and `MemberAgent::Remote` are ungated kernel data (a roster entry that names a peer and holds no connection); only the mesh builds one. The routing of delegates that run on a peer is the mesh's contribution to `RootParts`: `PeerRouting { table: Arc<dyn RoutingTable>, tools }` (`RoutingTable::resolved_provider_node(agent_id)` is what delegation reads at delegation time; `tools` are the two routing tools, registered after `delegate`, in the order `route_delegation_to_peer`, `use_remote_provider`) and `member_mesh: Option<Arc<dyn MemberMesh>>` (`MemberMesh::join(&LocalAgentHandle)`, what a member built by delegation does to join the runtime's mesh; the roster context holds it, so a member built later joins too). The mesh builds both before `build_root` (`agent/remote/peer_routing.rs`: `setup_peer_routing`, which also spawns the discovery loop that keeps the table current, and `MeshMembers`) and `querymt-agent` passes them in; a runtime without a mesh passes `None` and answers as before. **The rest of the runtime's mesh references (task 6.3, deviations.md DEV-54).** `EndpointResolver` has eight more members: `remote_profiles`, `remote_delegate_models`, `remote_set_delegate_model` (the profile and delegate-model handlers ask them when a request names another node or a session another node owns; `ext_profiles.rs` keeps `delegate_session_owner`, which only reads the local store), `remote_reference_glance`, `read_remote_history_page`, `ensure_remote_history_complete`, `remote_prompt_records` (the remote half of `querymt/session/history`, `lookup` and `toolContent`; the kernel's `HistorySource` is public for them) and `remote_session_events` (`acp/shared.rs::session_events`). `MeshAttach::attach(&LocalAgentHandle)` is what the profile host (`ProfileRuntimeHost::{set_mesh_handle, set_mesh}` take an `Arc<dyn MeshAttach>`) does to make a profile runtime join the mesh. `model_registry.rs` asks `RemoteModelEnumerator` (implemented by the mesh in `agent/remote/model_enumerator.rs`) instead of a `MeshHandle`. **Designed, not built (deviations.md DEV-83, "PROMPT SEAM"):** a built-in command handler, one per `Builtin`, that answers `session/prompt` for a parsed built-in before `ensure_writable` and without an actor (D6, "Built-in command handler"); it exists only from the redo of task 8.1 after 7.9.
- **Extensions the root adds before task 7.9.** Until the root builds the runtime with `AgentRuntimeBuilder` (task 7.9), the kernel builds the handle (`delegation::build_root`), so the root passes `ExtensionFactory` values (`RootParts::extensions`, `LocalAgentHandle::from_config_with`; from task 6.3 also the mesh's, which replaces the in-place `Mesh` and `RemoteSessions` extensions and `FeatureState.mesh`, deviations.md DEV-52), which the kernel calls with an `ExtensionEnv` (the runtime's configuration, session registry and `RuntimeState`; the model inventory was a field until DEV-64 made the `model_source` list port the one way a source reaches it: a map by type, an endpoints slot that `ExtensionEnv::endpoints()` reads and shutdown hooks, in which an extension keeps what its handlers and the rest of the runtime share; task 6.3, deviations.md DEV-55) and installs after the in-place extensions (task 3.11, deviations.md DEV-22). Each runtime built this way gets its own extension values, as D3 asks of profile runtimes. The mesh is two factories, `Mesh` and `RemoteSessions` (`agent/remote/extension.rs`, first in the list so the factories after it see the resolver it sets); `MemberExtensions` (`RootParts::member_extensions`) listed them again for the members delegation builds until the mesh part of task 7.9 (deviations.md DEV-102): since then the mesh's own `MemberInstaller`, registered by `Mesh::install` on the root's port, composes each member with the mesh's extensions and joins it to the mesh the root holds once it is built. The factory of the scheduler gives the root the typed `Arc<Schedules>` of the runtime it built (`SchedulesCell`), so no code looks up an extension through the runtime and `ScheduleControl` has no `as_any` (deviations.md DEV-22 (1), user decision (a)); code that holds only a handle reaches the scheduler through the `ScheduleControl` port. The root starts the extensions with `start_extensions`, and the scheduler is started by `Schedules::start` and stopped by `Schedules::stop` (D14), which `LocalAgentHandle::shutdown` calls first.
- **`LocalSession`** did not exist in the code (D3 and D7 speak of `LocalSession::runtime()`); phase 2 adds it in `agent/local_session.rs` over `ActorRef<SessionActor>`: `call(message, CallTimeouts)` returns `LocalCallError { NotRunning, NotDelivered, OutcomeUnknown(UnknownOutcome), Handler(E) }`, and `ext` / `ext_or_insert_with` keep `Arc<T>` values in a `TypeMap` that lives as long as the session's handle. `LocalSession::runtime()` came with task 5.4 (deviations.md DEV-44) as an inherent method that answers the session's own `SessionRuntime` (the `GetRuntime` message). It is not a way to the `AgentRuntime`: no text of this design that speaks of `LocalSession::runtime()` (D3, D6, D9) means the agent's runtime, and a stage handler does not reach the `AgentRuntime` through `StageCx` at all (below, deviations.md DEV-69).
- **`AfterCallCx`, `RestrictedCx`.** `AfterCallCx` has the ids, `cwd`, `model`, `permission_mode`, the result and the stored arguments (readable and writable), `records()`, `emit` and `raiser`; the turn's `TurnPolicy`, `allows_tool`, origin and `require_authority()` come with `TurnPrincipal` (tasks 3.9 and 5.1). `RestrictedCx` has `session_id` and `cwd`.

Phase 2 landed them as code with tests before any feature uses them (D14).

- **Typed ports.** `Ports` has one field per port: `Option<Arc<dyn P>>` for a single port and `Vec<Arc<dyn P>>` for a list. A lookup is a field read, and a port that does not exist does not compile. Every port trait is defined in the kernel, because the packages on its two sides may not depend on each other (D1). A feature that another feature is built from is reached by constructor argument, not by a port. Adding a port is a kernel edit and shows in the committed public-item list (D15).
- **`TypeMap`.** A small typed map (`TypeId` to `Box<dyn Any + Send + Sync>`, no `Clone` bound) in `querymt-agent-core`. It is used where the kernel cannot name the type: the handlers of a stage (keyed by the stage type), per-session extension state (D7), the per-call state a transport hands to a method handler (D4) and the state a feature's tools read (D5).
- **Stage handlers get a context and run in two phases.** `StageCx` gives the stage table that raised the stage and, when the stage belongs to a live session, its `LocalSession`, so a handler reaches its per-session state (D7). It does not give the runtime (deviations.md DEV-69, user decision (A)): a handler that needs something of the runtime takes it at install, from `ExtensionEnv` or from its extension's constructor, and keeps it (weakly when it would otherwise hold the runtime). No handler of tasks 7.1 to 7.6 reads the runtime. All `Decide` handlers run first, in contribution order. An error of one fails the raise, as a hook error fails the action today. If the outcome then blocks (`StageOutcome::blocks`), no `Enrich` handler runs. An `Enrich` handler only adds to the outcome; its error is logged at warning level and the raise goes on. This is the asymmetry the prompt path has today (Context). **A `Decide` handler folds its decision into the outcome so far**: it does not replace what an earlier `Decide` handler set. The one exception is the hooks extension's handler (one macro over the fifteen stages, `hooks/extension.rs`), which replaces the outcome (`*out = …`) with the engine's result; it may do so only while it is the only `Decide` handler of its stages. An extension that adds a second `Decide` handler to one of those stages first makes the hooks handler fold.
- **Where a stage table lives (deviations.md DEV-69, user decision (A)).** A turn holds its config and no runtime handle, so the table is per config: `AgentConfig::stages` (`StageSlot`, an `ArcSwap<StageTable>`; a clone of the config starts with the original's table and has its own slot). A turn raises through its config's table with `AgentConfig::raise` (D6); `LocalAgentHandle::raise` and `StageCx::new(&runtime)` read the same `Arc`. `install_extensions` stores the installed table in the runtime's config only after the runtime accepted the composition. The table also carries the two predicates that name no feature (D6, "Facts an extension states at install"). It becomes a `KernelContext` field with task 7.7 (D5). **The ports a turn asks live there too** (deviations.md DEV-78 item 4, DEV-80 item 1): the turn reaches neither `Ports` nor the runtime, so the `SessionTools` list and the `PromptExpansion` and `CommandCatalog` providers are carried on the config like the stage table, filled by both install paths (`install_extensions` and the lazy `installed()`), and the test of DEV-69 (`Arc::ptr_eq` for a root, a member and a lazily installing handle) covers them. Limits recorded as they are, with no code now: (1) the slot belongs to the config, so two handles built on one `Arc<AgentConfig>` share it and the last install wins; today only tests and `benches/session_load.rs` do that, until task 7.9 builds the runtime with `AgentRuntimeBuilder`. (2) `AgentConfig::hooks` is `pub` and writable after install, and a write after install leaves the table stale; the field goes in task 8.2. (3) The hooks handler replaces the outcome (the exception above). **Temporary until task 8.2:** `AgentConfigBuilder::build()` and the test-only `AgentConfig::set_hooks` build the table from `crate::hooks` (`hooks::extension::stage_table`), so that every config has the hooks before any install; both go in 8.2.
- **No lookup of another extension.** A feature that builds on another (D1) gets it as a constructor argument from the composition root. There is no `rt.extension::<T>()`.
- **A port nobody provides is `None` at run time.** That is the state "feature not composed". An extension that cannot work without a port calls `b.require(PortId::…)`, and building the runtime fails with `InstallError::MissingPort` naming the port and the extension (specs/agent-extensions, "A runtime does not start without a feature it needs").
- **Errors.** `InstallError` (`DuplicateMethod`, `DuplicateNotification`, `DuplicatePort`, each with the name and both extension ids, `MissingPort` and `DependencyCycle`), `ExtensionError` (start and stop, with its source) and `StageError` are `thiserror` enums marked `#[non_exhaustive]`. The builder knows which extension is installing, so a duplicate names both without either passing its id.
- **Async traits.** A trait held as `dyn` uses `#[async_trait]`, as `Tool` and `TurnMiddleware` do. A native `async fn` in a trait is not dyn-compatible.
- **No reference cycle.** `start` gets a `WeakAgentRuntime`. A method handler gets the runtime with each call (`CallCx::runtime`), so an extension has no reason to keep a strong reference. A stage handler gets no runtime (above); what it takes at install it keeps without a strong reference to the runtime.
- **Surface rules.** The kernel module `extension/` has `#![warn(missing_docs, unreachable_pub)]`. Outcome and answer enums are `#[non_exhaustive]` and `#[must_use]`. Each `dyn` trait has its own file, because a shifted trait span rebuilds every implementor (`middleware/middleware_driver.rs` states the cost).

What each hard-wired place becomes:

| Today | Becomes |
|---|---|
| `agent/handle/ext.rs` `ext_method_handler`, the lists in `control/capabilities.rs` `get_capabilities`, the constants `QMT_NOTIFICATION_*` in `acp/shared.rs` and `DOWNLOAD_PROGRESS_METHOD` in `agent/recipe_downloads.rs` | calls (D4) |
| the built-in tool list in `agent/builtin_tools/`, tools added by `agent/agent_config_builder.rs` | `b.tool(...)` |
| the fixed registration in `middleware/factory.rs` (`MIDDLEWARE_REGISTRY`) | one table value, `MiddlewareRegistry`, built once by the middleware package and passed to the root (`RootParts::middleware_table`) and, through the package's member installer, to its members; **not** `b.middleware_factory(...)` and **not** a default-drivers list port: nothing reads either (deviations.md DEV-156, user's root answer (3a) point 3; DEV-128 note) (D5) |
| direct calls into `hooks/engine.rs` and `agent/repository_delivery.rs` from `agent/execution/`, `agent/session_actor.rs`, `agent/session_materializer.rs` and `agent/handle/` | stages (D6) |
| the `delegate` and `write_file`/`apply_patch` branches of `agent/execution/tool_calls.rs` `record_tool_side_effects`, `agent/execution/wait.rs` `DelegationRecovery` | `Tool::after_call` and `WaitSet` (D6) |
| `agent/execution/tool_calls.rs` `restricted_mesh_tool` | `Tool::restricted_definition` (D6) |
| `agent/session_materializer.rs` `supports_restricted_cold_resume` | a fact each extension states at install (D6) |
| the skill branch of `agent/execution/turn.rs` `build_tool_set`, `agent/execution/transitions.rs` `announce_skill_problems` | `SessionTools` list (D6) |
| slash expansion and the steering rejection of `agent/session_actor.rs` (`slash_commands::try_expand`, `expander::reject_steered_command`), `From<SteeredCommandError> for AgentError` in `error.rs` | `PromptExpansion` (D6, deviations.md DEV-80) |
| the session's command registry, its file watch and reload in `agent/session_materializer.rs` and `agent/slash_reload.rs`, the ACP command catalog of `agent/handle/core.rs` | `CommandCatalog` list (D6) and skills' per-session state (D7); the kernel keeps the built-ins and sending the update |
| the worktree steps of `agent/session_materializer.rs` | `SessionPlacement` (D6) |
| mesh export in `agent/session_registry.rs` `SessionRegistry::register_prepared_session`, `SessionExports::set_mesh` and `publish_scope`, `PreparedSession::register_in_dht`, the mesh handle of `SessionMaterializer` and `SessionActor::with_mesh` | `SessionObserver` list and mesh extension state (D8) |
| `agent/remote/actor_ref.rs` `SessionActorRef::Remote` and the remote arms of `agent/handle/session_operation.rs` | `EndpointResolver` (D9) |
| `agent/handle/session_control.rs` `session_host`, `bound_session_handle`, `member_hosting_session`, `owned_session_ref` and the other uses of the profile host in kernel-list files | `SessionHost` list (D3) |
| `agent/remote/node_manager.rs` `get_or_start_scheduler`, `start_scheduler`, its scheduler slot and its `PeerScheduleMutation` code | `ScheduleControl` (D14, task 3.10) |
| `session/provider.rs` use of `agent/remote/provider_host_backend.rs` `hosted_provider` | `TurnPrincipal::wrap_provider` (D6) |
| the mesh half of `session/provider.rs`: the mesh handle and fallback flag of `SessionProvider`, the build of a provider pinned to another node (`MeshChatProvider`), the mesh fallback after a local miss, the remote contract and quota inputs of `ProviderSnapshot` | `ProviderRoute` (D6, task 5.2) and mesh extension state |
| the `cfg(feature = "remote")` functions in `model_inventory.rs` (the remote listing) | `ModelSource` list (D6), in the wide form of task 6.1 (`agent/remote/model_source.rs`) |
| the recipe branches of `agent/session_actor.rs` `apply_model_selection`, `SessionActor::apply_recipe_selection`, the `recipes` slot of `session/provider.rs` `SessionProvider`, the `recipe:` test in `session/recipes.rs` `reported_model_id` | `ModelSelection` (D6) |
| `delegation/member.rs` `build_local_member` and `inherit_runtime` | `MemberInstaller` list (D3) |

**Two orders, kept apart.** A change to one cannot change the other.

*Contribution order* is the order of the composition root's list: worktree, hooks, providers, middleware, delegation, mesh, skills, dotagents, scheduler, the root's own extensions (profiles, repository knowledge delivery, plugin update), ACP. It decides the order of tools, of the providers of a list port and of the handlers within one phase of a stage, and nothing else. What has more than one contributor, and what pins its order:

| Contribution | Order | Pinned by |
|---|---|---|
| tools offered to the model | the kernel's built-ins, then each extension's in list order | the cache-prefix tests (`agent/execution/prefix.rs`, `agent/prompt_usage_tests.rs`) |
| `ModelSource` | the providers package builds its own list, then appends each source in list order | the `model_inventory.rs` tests |
| `MemberInstaller` | list order; each installer writes its own part of the member's builder | the member parity test (D3) |
| `SessionHost` | profiles, then delegation; the first that claims the session answers | the handle tests |
| stage handlers | decide phase, then enrich phase; list order within a phase | task 7.3 records today's order per stage |

`SessionTools` and `SessionObserver` have one provider each today.

*Lifecycle order* is computed from what each extension declares in `after`: `After::Extension(id)` for an extension it is built from (D1) or whose work its own runs start (the scheduler declares delegation: a scheduled turn can delegate, so the scheduler stops before delegation; task 7.9, deviations.md DEV-118), and `After::Port(id)` for a port it calls while it runs. `start` runs so that every extension follows what it declared, with the list order as the tie-break. A declared port that nobody provides adds no constraint. A cycle fails the build with `InstallError::DependencyCycle`. `stop` is the reverse of `start` (specs/agent-extensions, "Features start after what they depend on and stop in reverse", "An aborted startup stops what it started"). The test `lifecycle_order_of_the_default_composition` records the computed order (task 7.9).

Delegation and the scheduler both call the mesh through `EndpointResolver` and declare it (delegation's peer paths are cut to ports in task 6.2, before the mesh moves; deviations.md DEV-52). Two things follow, and both differ from today (Context):

- **Start:** the mesh is joined before the delegation listener starts. Today the listener starts first.
- **Stop:** the scheduler stops first, then delegation with its member runtimes, then the mesh, and the kernel state last. Today delegation and its members stop before the scheduler. The mesh still stops after delegation, as today. The delegation extension shuts its member runtimes down in its own `stop`.
- **Lifecycle of the delegation service (deviations.md DEV-97, user decision (A), 2026-12-21).** The delegation extension's `start` creates the orchestrator and starts its listener; its `stop` stops the service (no new claims, listener drained, running delegations cancelled) and shuts the members down. `build_root` no longer starts the service and the handle has no `delegation_service` field. A caller that builds a root with `build_root` and never calls `start_extensions` has no service: a `delegate` call then fails with an error that names the cause instead of waiting for an outcome that cannot come. Members of a root that was never started are still shut down by `shutdown` and by `build_root`'s failure path, through the member-runtimes list port (D3), so the kernel's loop names no delegation type. The stop order is unchanged by this when the delegation stop ends within its deadline (user decision on deviations.md DEV-99, point 5, amending point 6 of DEV-97): the other extensions, delegation, the members, the runtime's own shutdown; the overrun case is under "Stopping" below. After task 8.3 the order is whatever the `after` declarations of task 7.9 compute.

**Stopping.**

- Each `stop` has a deadline, 5 s by default. The whole shutdown has a cap, 15 s by default. Both numbers are choices, not measurements; task 2.3 records how long today's shutdown takes in the handle tests as the reference.
- An extension still stopping at its deadline is logged at warning level. Its `stop` future is moved to a detached task and keeps running, and shutdown goes on with the next extension. The future is not dropped, because a `stop` cut off at an await point could leave a lease or a published name behind.
- When the cap is reached, every remaining `stop` is started in order and detached at once.
- Today's shutdown waits only for delegation and its members (Context). With this change it can take longer, by at most the cap.
- **Delegation's stop under the deadline (deviations.md DEV-99, user decision (A), 2026-12-22).** The delegation extension's `stop` (service stop, then the members' shutdown) runs under the same 5 s deadline. Measured with five delegations that ignore their cancellation (the default `max_parallel_delegations`): the stop took 6.0 s when `cancel_active_delegations` waited one second for each delegation in turn (shutdown returned at the 5 s deadline with two delegations still `Running`); it takes 2.0 s now that all tokens are cancelled first and the one second is waited for all of them together (the listener's own second comes first). A delegation's terminal status and the settle step are as before. **The overrun case, as it is:** if the stop still overruns its deadline (for example members that take long to shut down), `shutdown` returns and the stop goes on in a detached task. The kernel's member loop then runs and may shut members down before their delegations are cancelled. In a process that goes on (a profile reload) the detached stop finishes in the background. At process exit it does not: the runtime stops with the process, and the delegations the stop had not reached stay `Running` in the store. What a restart does with such a row is an Open Question (below).
- A port keeps answering after its provider stopped: with the answer of a missing provider for a lookup, and with a refusal for a call. It never waits. Each port trait's documentation states its answer, and `port_called_after_stop_answers_without_waiting` checks the rule with a test extension (task 2.3).

`tokio_util` `CancellationToken`, already a dependency, carries the stop signal. `start` and `stop` replace the hand-written `LocalAgentHandle::shutdown` and the fields `delegation_service`, `scheduler_handle`, `slash_global_watch`, `mesh` in `agent/handle/mod.rs`.

**Alternatives considered:**
- *Ports stored by `TypeId` behind `Slot` and `Chain` marker traits, so that a feature can define a port* (the second draft). Rejected: no port in this design is defined by a feature. The two sides of a port may not depend on each other, so its trait has to be in the kernel, and a feature that builds on another gets it as an argument. The registry gave a run-time lookup that can miss and bought nothing that is used.
- *One list for every order* (the second draft). Rejected: stopping in the reverse of the list stopped the mesh before delegation, which calls it, and a fix to the lifecycle would have changed the tool order and with it the cache prefix.
- *Twelve named contribution methods on one `Registry`* (the first draft of this design). Rejected: it gave six mechanisms (a name registry, ordered lists, first-match resolvers, a lookup of other extensions, closures sent into the session actor, a sibling actor), every new contribution was a kernel edit, and three of the twelve did not match the code: nothing contributes prompt text (slash expansion, which replaces the prompt text, is the single port `PromptExpansion` of D6, deviations.md DEV-80), worktree binding decides where a session lives, and an event projector needs per-connection state.
- *Global registration with `inventory` or `linkme`.* Rejected: the composition root should state what a build contains, in order, and tests and member runtimes must be able to compose a subset.
- *One trait per contribution point, no common `Extension`.* Rejected: start and stop order need one list.
- *Stages with exactly one handler.* Rejected: repository knowledge delivery runs after the hooks at the same points and reads what they added.
- *Stage handlers without phases, each reading the outcome to see whether an earlier one blocked.* Rejected: a delivery handler that forgets the check marks cards as delivered for a prompt that was refused.
- *`http::Extensions` as the typed map.* Rejected: its `insert` requires `Clone`.
- *`jsonrpsee` `RpcModule`, or the ACP SDK's `JsonRpcRequest` derive, for methods.* Rejected: the first is a new dependency (D13) and has no availability that depends on state. The second would make `querymt-agent-protocol-types`, which builds for wasm and depends only on the schema crate, depend on the SDK.
- *`tokio-graceful-shutdown` for the lifecycle.* Rejected: it is built around a value that owns the process's top level, and its documentation does not promise a stop order.

### D3. `AgentRuntime` replaces `LocalAgentHandle`

The kernel's `AgentRuntime` holds what every agent needs: the kernel context (D5), the session registry and materializer, the client bridge state, default mode and reasoning effort, the method router, the ports and the installed extensions. The name `Runtime` is not used: the kernel already has `SessionRuntime`, the `GetRuntime` message and `LocalSession::runtime()` (which answers the session's `SessionRuntime`, not the `AgentRuntime`; D2), and tokio's `Runtime` is in scope in several files.

The methods in `agent/handle/{core,session_control,session_lifecycle,session_config,session_operation,send_agent_impl,send_agent_lifecycle,send_agent_config,agent_handle_impl,admin_cancel,runtime_observation}.rs` stay on it. `extension/runtime.rs` stays too, as a twelfth file (deviations.md DEV-120): it is the extension machinery on the runtime (`start_extensions`, `stop_extensions`, `call_extension_method`, `extension_start_order`) that D2 gives to the kernel. `agent/handle/handoff_steps.rs` is a kernel file too and is on the kernel file list (deviations.md DEV-121, DEV-125): the `OwnerHost` and `HandoffHost` implementations of the runtime, the handoff summary and the pending-successor steps; `impl OwnerHost for AgentRuntime` and the summary stay for good (D5), the `HandoffHost` impl, `op_host` and the pending-successor steps move with task 8.11. `agent/handle/{ext,utils,ext_methods,ext_session_ops,ext_session_history}.rs` are kernel files on the kernel file list too (deviations.md DEV-125, user decision (c)): `impl Core` with the capabilities answer and `handle_ext_method`, the error-chain and JSON helpers, the in-place `Core` and `Sessions` extensions with `FeatureState`, and `impl Sessions` with `HistorySource`; the in-place `Profiles` extension and `ProfileSessionHost` of `ext_methods.rs`, with the `DelegateModelsChanged` declaration they alone register, move with task 9.6. Every other `impl LocalAgentHandle` file moves to the package named in D1 and becomes methods on that extension taking `&AgentRuntime`. `WeakAgentRuntime` and `AgentRuntimeBuilder` get their final names in phase 2; until task 7.9 renames the handle, a signature that says `AgentRuntime` here takes `LocalAgentHandle`.

`send_agent.rs` `SendAgent` stays the ACP-facing trait and is implemented by `AgentRuntime`. Extension methods are dispatched by the router, not by `SendAgent::ext_method` matching names. `SendAgent::as_any` is removed. The trait gets `fn local(&self) -> Option<&AgentRuntime>`, answered by its one production implementor, and the about 14 downcasts use it. A trait that names its implementor is not an abstraction; it is kept because the transport tests implement `SendAgent` with doubles (`acp/shared.rs` `CancelTestAgent`, `Dummy`), which answer `None`. Removing the trait is not part of this change.

There is no trait over the whole handle. Where a feature needs something from another, it is a port (D2) or a constructor argument.

**More than one runtime per process** (Context):

- **Profile runtimes are separate roots.** Each is built by the same builder and installs its own extension values. What the process shares (plugin registry, storage, event fanout, shared OAuth servers, the mesh handle) is passed by `Arc` through `AgentInfra`, as today. Each starts and stops its own extensions, so each has its own scheduler extension, which runs a scheduler when it holds its storage's lease (profiles over one storage share the first profile's scheduler, as today; deviations.md DEV-25).
- **Member runtimes are derived from their parent.** The delegation extension calls the kernel's `AgentRuntime::derive_member(&MemberBuildSpec)`. It builds a kernel runtime from the spec (model, tool policy, MCP servers, mode, permissions) and then runs the parent's `MemberInstaller` list on the member's builder:

  ```rust
  pub trait MemberInstaller: Send + Sync {
      fn install_member(
          &self,
          member: &MemberBuildSpec,
          b: &mut AgentRuntimeBuilder,
      ) -> Result<(), InstallError>;
  }
  ```

  Skills install the member's catalog, hooks its stage handlers, the middleware package its drivers, worktree the shared placement, the providers package the shared recipe service behind `ModelSelection`, the root the shared repository knowledge, the mesh its shared state. The snapshot policy and backend are kernel settings, and `derive_member` copies them itself, as `inherit_runtime` does today. This replaces `build_local_member`, `inherit_runtime` and the member call of `LocalAgentHandle::set_mesh_local`, and it is why delegation no longer names those packages (D1). A member runtime has ports, tools, middleware and a method table, and no extension lifecycle of its own. `MemberBuildSpec` is plain data built from configuration and moves to `querymt-agent-config`.
- **`MemberBuilder` is interim; the port is the source (deviations.md DEV-92, user decision (B) of 2026-12-20).** Until members are built with `AgentRuntimeBuilder` (the skill catalog, middleware drivers, workspace service and repository knowledge are still `AgentConfig` fields until 7.3, 7.4, 7.10 and 8.3), `install_member` takes `&mut MemberBuilder`, the kernel type that wraps the member's `AgentConfigBuilder`, its extension factories and its after-build steps, in place of `&mut AgentRuntimeBuilder`. `MemberBuilder` goes when members are built with `AgentRuntimeBuilder`. The port is the only source of installers: each in-place extension (skills, middleware, worktree, knowledge delivery; the mesh with 7.9) registers its own `MemberInstaller` and takes its inputs at its own install, not from `DelegateBuildParams`; delegation does not build an installer list, and `agent/member_installers.rs` names no delegation type. `derive_member` runs the parent's port. Timing does not change: the configured delegates are still built inside `build_root` and a bad entry still fails `build_root`. They enter the roster as pending members and are built right after the root handle is installed, before `build_root` returns, not at `start_extensions` (`build_root` has callers that never start the extensions). The installers run in the order they were applied before (skills, middleware, worktree, knowledge delivery) and a failing installer's error is passed on unchanged.
- **A test compares a member with its parent.** `install` and `install_member` are two paths that nothing else keeps in step: a member has recipe selection today only because every builder sets the recipe service (Context), and it would lose it without an installer. `member_gets_what_its_parent_provides`, in the composition root, builds the default composition, derives a member and compares the two: for every `PortId`, every stage and every session-scoped method, whether each has a provider. The accepted differences are a list in the test, each with its reason (a member has no scheduler, no ACP and no `SessionHost`). A new port, stage or extension that is not on the list fails the test (task 7.8).
- **The owner of a session is found through a list port.** One connection serves sessions of several runtimes (Context). A method call is served by the connection's runtime, and a handler that is about a session asks `SessionHost` for the runtime that owns it (D4). `SessionHost` is a list port:

  ```rust
  #[async_trait]
  pub trait SessionHost: Send + Sync {
      /// The runtime that owns `session_id`, built if needed. `Ok(None)`: not a session of this host.
      async fn resolve(&self, session_id: &str) -> Result<Option<HostedSession>, Error>;
      /// The same, without building a runtime or loading a session.
      async fn resolve_loaded(&self, session_id: &str) -> Option<HostedSession>;
      /// Gives a stored session that has no owner one, where the host does that today.
      async fn adopt(&self, session_id: &str) -> Result<(), Error> { Ok(()) }
      /// Called when the session is deleted.
      async fn forget(&self, session_id: &str) {}
  }
  ```

  `HostedSession` is the owning runtime and the fields the host's errors report today (`profileId`, `agentId`). The profiles extension provides the port from the session bindings and the delegation extension from its built members. It replaces `agent/handle/session_control.rs` `session_host`, `bound_session_handle`, `owned_session_ref`, `member_hosting_session` and `adopt_unbound_session_binding`. `SessionHost` also keeps the binding read, `session_binding(session_id) -> Option<SessionProfileBinding>` (default `None`).
  **`ProfileHost` is a new seam (deviations.md DEV-119, user decision (b) of 2026-12-24).** The earlier sentence that `list_profiles`, `active_profile_id` and `workspace_profiles` move with their functions is withdrawn: the functions that call them (`session_config_options`, `load_session`, `new_session`, `workspace_capability`, `confirm_session_profile`) are kernel functions and stay. `ProfileHost` is a single port, one provider, read from the ports (`rt.ports().profile_host()`); there is no lookup in the `SessionHost` list and no flag on a host. It has what is not a question of who owns a session, at most ten methods, each recorded in task 7.9 with its calling file and package; it has eight: `configured`, `list_profiles`, `active_profile_id`, `runtime_for_profile`, `set_session_binding`, `materialized_runtimes`, `workspace_profiles`, `owner_profiles`. The peer-side answers for delegate models are not on it (point 5 below). The profiles extension provides it from the profile manager slot (always present in the default composition; `configured()` says whether a manager is set, and then every method answers as for a runtime without profiles). The types its methods name (`ProfileMetadata`, `SessionProfileBinding`, `ProfileRuntimeView` with `ProfileSource`, `ProfileConfigKind` and the provider lock types) are kernel data in `extension/profile_binding.rs`; the catalog types (`ProfileDocument` with its `Config`, `ProfileProviderRequirement`, `ProfileProviderMode`) stay in `profile_host.rs`. A member runtime gets the port from the same in-place extension, with no profile manager (`configured()` is false); `member_gets_what_its_parent_provides` checks it (task 7.9). `ProfileRuntimeHost` moves to the composition root with `profile_host.rs` and loses `set_mesh_handle` and `set_mesh`: each profile runtime composes its own mesh extension over the shared handle.
- **Readers of delegation state that stay in the kernel (deviations.md DEV-91, user decision (A) with constraints, 2026-12-20).** After task 8.3 the kernel package may not name the roster, the override store or the holds, because they live in `querymt-agent-delegation`, which depends on the kernel. These readers stay in kernel files and get these routes, and no others; the limit is ten new kernel `pub` items for all of them, each with its calling package, and a fifth new seam is a stop (report, do not go on):
  1. *The hold (`is_held`).* No predicate. The hold map stays kernel state on the runtime under a neutral name (a session an extension holds busy), with `hold` and `release` `pub` for `querymt-agent-delegation`; the unload checks (`session_control.rs` `session_is_busy_in_runtime`, `unload_idle_in_runtime`) read it. Reason: the hold is taken on the member's runtime, and a predicate exists only where the delegation extension is installed. Same guard, same lease, same order of release as today.
  2. *Member runtimes.* One list port, provided by the delegation extension, for the walks of `elicitation.rs` (`take_pending_elicitation_sender`, `push_agent_pending_maps`, `push_agent_registries`), `runtime_observation.rs` (`observe_session_runtimes`), `core.rs` `remove_session_bridge_routes_from_handle` and `ext_methods.rs` `ProfileSessionHost::resolve_loaded`. Each site keeps its meaning: built members only, or built on first use (`profile_host.rs` `ProfileRuntime::delegate`). The task lists which site is which before the trait is written. *Which is which (task 7.9, DEV-97):* built members only: the three walks of `elicitation.rs`, `runtime_observation.rs` `observe_session_runtimes` (the registries of the root's built members), `core.rs` `remove_session_bridge_routes_from_handle` and `ProfileSessionHost::resolve_loaded`, and the member loop of `shutdown`; the roster's member ids, each built on first use: the second walk of `observe_session_runtimes` (`session_handle(id)`) and `ProfileRuntime::delegate`. The port `MemberRuntimes` has the first reading (`built`); the second reading needs its own method, which task 8.3 adds when it moves the roster. *The port now also carries the roster's infos and the override store (deviations.md DEV-100, user decision (A), 2026-12-22):* `infos()` (every roster member, in the roster's order, building none), `configured_model_id(id)` (building none) and `model_overrides()` (the `DelegateModelOverrideStore`), read by the delegate-model handlers and `handle_ext_profile_agents` of `ext_profiles.rs`, by `observe_session_runtimes` and by `clear_delegate_model_overrides`; and `ReportParts::initialize_meta` carries the delegation block of the `initialize` `_meta`. All four are provided by `DelegationMembers`, the extension every root installs, not by `DelegationExtension`, so a root with delegation disabled keeps its `_meta` block and its agent list. The name `MemberRuntimes` is revisited when 9.6 moves the handlers out of the kernel.
  3. *Initialize `_meta`.* The delegation extension contributes its block of `build_delegation_meta`; the JSON is identical, key and field order included. One test, named by the task, covers the three callers (`agent_config.rs`, `session_config.rs`, `send_agent_lifecycle.rs`).
  4. *Overrides.* `delegate_model_overrides` is cleared on close and on delete, not on unload, and for the profile runtime's store as today. The task says which signal carries it; if it needs a new stage or port method, it names it and its one caller. A profile-host call from the delegation package is a stop.
  5. *`ext_profiles.rs`.* Each of its seven sites is either a delegate-model handler, which moves with delegation, or a read through the port of point 2. A site that fits neither is a stop; task 9.6 is not pulled forward. *The owner's answers to a peer (task 7.9, deviations.md DEV-119; the user's decision, "Route via router, with these constraints", quoted in DEV-119):* the mesh's node manager answers a peer's `GetRemoteDelegateModels` and `SetRemoteDelegateModel` through the owner runtime's method table (`querymt/session/delegateModels` and `querymt/session/setDelegateModel`), called with the extras marker `NoForward`, which tells the handler to answer from the runtime's own binding and store and to pass nothing on (no `delegate_session_owner` lookup, so no call to another node and no "session location conflict"). No new port: the kernel has the marker (one public item, calling package `querymt-agent-mesh`) and the node manager holds the runtime weakly, set by the mesh extension's `start`. The handlers move with delegation, and the node manager's call does not change.
  6. *Order.* 7.8, then the start/stop lifecycle and the `SessionHost` replacement of 7.9, then 8.3; no rename, no profile-host cut.
- **The temporary handle goes.** The closure of `AgentBuilder::middleware` takes `&FactoryCx` (D5) and not the handle, so `delegation/root.rs` `build_root` builds one handle. The examples in the repository ignore the closure's argument.

### D4. Method routing and the capabilities report

A method and a notification are types, so a name is written once:

```rust
pub trait Method: 'static {
    const NAME: &'static str;
    type Params: DeserializeOwned + Send;
    type Reply: Serialize;
    /// The answer to parameters that do not parse; the default is the router's.
    fn invalid_params(error: serde_json::Error) -> Error { /* invalid-params, {"error": …} */ }
}
pub trait Notification: 'static {
    const NAME: &'static str;
    type Payload: Serialize;
}

b.method::<ListSchedules>(Self::list_schedules)   // async fn(&Self, CallCx<'_>, Params) -> Result<Reply, Error>; the future must be Send
    .when(|rt| /* available in this state */)
    .session_scoped(|params| &params.session_id)
    .attach_first();
let changed: Notifier<SchedulesChanged> = b.notification::<SchedulesChanged>();
```

A registration stores a boxed handler and, with it, what is spread over three places today:

- **The parameter type.** The router parses once and, when the parameters do not fit, answers without calling the handler. The answer is the method's: `Method::invalid_params` gives the router's shape (invalid-params with `{"error": …}`) by default, and a method whose answer has another shape today (`{"message": …}`, a bare string, the mesh access `invalid()`) states that shape there, so the wire answers are kept (specs/agent-extensions, payload shapes). A handler that reads its parameters leniently today (`unwrap_or_default` in `ext_auth.rs`) gets the same result from serde on its `Params`: `#[serde(default)]` fields, and for `querymt/auth/status`, which took any malformed parameters as "no filter", a `Lenient<T>` wrapper whose `Deserialize` falls back to `T::default()` (deviations.md DEV-15). The handler files in `agent/handle/` each carry their own copy of the parsing helper today; the copies go as each method gets typed `Params` (tasks 3.2, 3.11 and group 8; in place, task 3.1 registers every method with `RawParams`, deviations.md DEV-11).
- **Availability** (`when`), a predicate over `&AgentRuntime` that reproduces a condition of `get_capabilities`.
- **Session scoping** (`session_scoped`, `attach_first`): where the session id is and whether the session is attached before the call. `acp/shared.rs` hard-codes both by method name today (`querymt_session_id_from_request`, `attach_before_querymt_ext_method`). The transport asks `SendAgent::ext_method_scope(method, params)` instead; the runtime answers it from its router, and a transport test double answers `None` by default (deviations.md DEV-13). An empty session id is no scope.

`ext_method_handler`'s doc comment explains why each handler future is built in its own function (a single `match` made one 673 KiB frame); the router keeps that property because each registration is its own function.

`querymt/capabilities` lists a method when it is registered and available, and a call to a registered method always reaches its handler, so a method of a present but inactive feature keeps its present answer (specs/agent-extensions, "A method of an absent feature is not found"). An unregistered name is answered by the router with `-32601`. Only a registered notification can be sent: `b.notification` returns the typed `Notifier` that sends it.

**Every call is served by the connection's runtime.** A registration marked `session_scoped` tells the transport which session the call is about and, with `attach_first`, that it attaches the session first; the router does not hand the call to another runtime. The handler finds the runtime that owns the session through the `SessionHost` list (D3), and `CallCx` carries the connection's runtime. `querymt/capabilities` reports the connection's runtime. Task 3.1 found that every session-scoped handler reads state of the connection's runtime and not only of the owner (`steer`, `queue` and `discardQueuedInput` its remote bookmarks and attachments; `runtimeState` and `tools` its materialized profile runtimes and delegates; `setDelegateModel` and `delegateModels` its profile host, which a profile's own runtime does not have; `remote/attachSession` its connect coordinator and the attachment it installs), and that a hand-over would change answers: the connection's lookup reports `profileId` and `agentId` in the "unknown session for bound runtime" error, the owner's own lookup does not. So the handler resolves the owner, as it does today, and nothing of the connection is passed through `CallCx` for it (deviations.md DEV-12).

**Methods only a transport can serve.** A handler gets a `CallCx`: the runtime and a `TypeMap` filled by the caller. The ACP transport puts its connection id and its elicitation-recovery registry there. `querymt-agent-acp` is an extension and registers the two elicitation-recovery methods, which only its dispatcher serves today (Context). Called without connection state, they answer the denial the dispatcher gives today for a transport without recovery. Because that denial comes before invalid-params today, these two methods have `Params = serde_json::Value` and their handlers parse the request after reading the connection state (deviations.md DEV-16). "Every listed method is served" then holds for them too.

**A condition that spans two features.** `get_capabilities` lists the profile methods and their notification when profiles exist or a mesh is running. The profiles extension registers them with a predicate over a kernel fact: its own state, or an `EndpointResolver` that is present and active. Neither extension names the other.

**The report types are a contract, not kernel code.** `CapabilitiesInfo`, `ControlFeatureInfo`, `ControlTransportInfo`, `ControlAgentInfo` and `ElicitationRecoveryCapability` move to `querymt-agent-protocol-types` unchanged, with their `#[typeshare]` attributes (D1). The kernel's `get_capabilities` fills `methods` and `notifications` from the router and sets the kernel-owned flags. An extension contributes with `b.report(|parts, rt| ...)`, where `parts` gives the feature flags, the transport description and the optional fields, and not `methods` or `notifications`. A new feature flag is an edit of the contract package and of its extension, not of the kernel.

A golden test (task 3.5) records the report for the builds and states listed in task 1.4 and fails on any difference other than those the spec names. `listed_method_is_served` (task 3.4) asserts that the handler of each listed method was reached. An error code other than `-32601` is not enough: the router answers invalid-params before any handler runs, so that check would pass for a handler that is never called.

**Golden tests per package (task 3.15).** The baseline files are the report of the whole runtime. The kernel's golden test composes only the kernel's own extensions and compares what the kernel registers: `control/capabilities_ownership.rs` (`test-support`) holds one table, `EXTRACTED`, with a row per extracted package (its method and notification prefixes and its `features` flags), and `without_extracted` takes those items out of the baseline before the comparison. The full composition (`crates/agent/tests/it/capabilities_golden.rs`, and `lan_mesh_capabilities` for the mesh case) checks each package's own slice, `Extracted::owned`, of the composed report against the same baseline files, in every state of the build. An extraction adds one row to the table (step (d) of group 8) and no test and no new baseline file; a row that claims too much makes the kernel test fail on the items it lost, one that claims too little makes it fail on the items it gained.

### D5. `KernelContext` replaces `AgentConfig`

`AgentConfig` keeps the fields the turn loop reads on every turn and loses the rest:

| Stays (kernel) | Moves to |
|---|---|
| `stages` (the per-config stage table with its predicates, D2, D6; task 7.7), `provider`, `storage`, `event_sink`, `tool_config`, `tool_registry`, `middleware_drivers`, `auth_methods`, `mcp_servers`, `shared_oauth_servers`, `max_steps`, `permissions`, `max_prompt_bytes`, `execution_timeout_secs`, `execution_policy`, `compaction`, `pending_elicitations`, `session_mcp_attachment_source`, `session_bridges`, `default_mode`, `default_reasoning_effort`, `workspace_manager_actor`, `context_window_override`, `stored_shape_check`, `todo_store`, `snapshot_policy`, `snapshot_backend`, `snapshot_gc_config` | |
| | delegation: `roster`, `delegate_model_overrides`, `delegation_wait_policy` |
| | worktree: `workspace_service` |
| | skills: `skill_catalog`, `slash_command_registry`, `slash_commands_config` |
| | hooks: `hooks` |
| | scheduler: `schedule_repository` |
| | root (knowledge delivery): `knowledge_store`, `repository_knowledge`, `repository_delivery`, `repository_retrieval_usable`, `counted_in_retrieval_usable` |
| | removed: `owner_host` (the owner is the `AgentRuntime`) |

**The middleware table (task 8.8, deviations.md DEV-156 to DEV-158).** The kernel owns one value, `MiddlewareRegistry`, that carries the named factories, the default drivers (per default: entry type, driver name, condition, build) and the builder of the step-limit driver. A package builds it once (`querymt-agent-middleware`, `middleware_table()` and `member_factory(table)`, moved by task 8.8); `build_from_entries(entries, existing, config, table)` names no package type and keeps the order and the skip rules; the root gets the table through `RootParts`, assembling before `from_config_with` installs, as before; members get the same value through the package's `MemberInstaller`, which the composition root lists. A runtime built without the table (`MiddlewareRegistry::empty()`) has no named factory and no default, and an entry fails with `unknown middleware type`. There is no `b.middleware_factory` and no default-drivers list port. `max_steps` stays on `KernelContext` and is enforced by the table's step-limit driver, kept beside `middleware_drivers` (`KernelContext::with_step_limit`) and first in `create_driver`'s chain; `build_root` refuses a root whose `max_steps` no driver of the chain reports (a new text that names no package type), and a runtime built through `from_config`/`from_config_with` is **unenforced**: it is not checked and logs one warning (DEV-158). New kernel items: `MiddlewareRegistry::{empty, register, register_default, register_step_limit}` and `KernelContext::with_step_limit`.

`MiddlewareFactory::create` takes `&FactoryCx` instead of `&AgentConfig`. `FactoryCx` has the three things the factories read today: `event_sink`, `tool_registry` and `execution_policy`. The closure of `AgentBuilder::middleware` takes the same value (D3).

The two mesh-related methods of `Middleware` answer different questions and stay two methods. `fallback_context_tokens` is a context-size default that the mesh provider host also reads; it loses its `cfg(feature = "remote")` and keeps its name. `supports_restricted_mesh` is renamed `supports_restricted_turns`, and the turn loop asks it when the turn's `TurnPolicy` is restricted (D6).

`querymt_agent_services` `ToolContext` gets `fn extensions(&self) -> &TypeMap`, read as `cx.extensions().get::<T>()`. A generic method would make the trait unusable as `dyn ToolContext`. Getters that only one feature's tools read (`workspace_service`, `knowledge_store`, `repository_knowledge`, `workspace_query_bridge` and the others task 7.10 lists) become lookups as their feature leaves. `owner_host` and `as_any` are removed, and no per-feature getter is added after this change.

The kernel cannot name what goes into that map, so an extension registers it: `b.tool_state(Arc<T>)` at install. The kernel puts every registered value into the map of each tool context it builds. A lookup that finds nothing means the feature is not composed, and the tool gives the answer it gives today when its getter returns `None`. This is a lookup that can miss at run time, the same trade as a port nobody provides; it is limited to tools, which are built without knowing the runtime they will run in.

`provider` (`session/provider.rs` `SessionProvider`) stays without its `recipes` slot, `set_recipes`, `recipes()` and `recipe_provider_name`. The recipe service and the handle's `recipe_downloads` become state of the providers extension, which builds the service where `agent/agent_config_builder.rs` calls `RecipeService::from_environment` today (built in 7.12: the extension's `Recipes::new` reads the environment; the service is kept as `RecipeState` in the provider's `extension_state` map, which the model listing reads, because the provider is built before the runtime). The one thing `SessionProvider` keeps for recipes is one slot for the `ModelSelection` port with its setter `set_model_selection`, which the extension fills at install; the provider asks it `pinned_artifact_of` (D6) when a host-added provider no longer resolves. Tests that called `set_recipes` replace the service with `RecipeState::set`. `SessionProvider::is_profile_model` stays: it names no feature.

The struct is renamed `KernelContext` when the last feature field leaves, so the rename is one mechanical commit.

### D6. Seams in the turn loop

The kernel names no feature in a turn. What features need from a turn is one principal trait, a set of stages, two methods on `Tool` and seven ports (D2; `PromptExpansion` and `CommandCatalog` added by deviations.md DEV-80).

#### `TurnPrincipal`: who asked for this turn

`agent/session_actor.rs` `TurnAuthority` becomes `{ Local, External(Arc<dyn TurnPrincipal>) }`. `PeerTurn` moves to the mesh package almost unchanged and implements the trait. The trait answers what needs the principal's state. What the turn loop reads on every step is a plain value, `TurnPolicy`, computed once when the turn starts.

| Member | Replaces |
|---|---|
| `origin() -> OriginId`, `origin_label()` | `TurnAuthority::can_control`, `owns_schedule`, the `"peer"` label in `delegation/core.rs`. `OriginId` is a newtype compared by value, so no principal is downcast to compare two of them |
| `check(binding)`, `check_mutation()` | `PeerTurn::grant_for`, `PeerTurn::check_mutation`, the peer branch of `agent/execution/turn.rs` `TurnEnv::require_turn_authority` |
| `revoked(binding)` (a future that ends the turn) | `PeerTurn::revoked` |
| `policy() -> TurnPolicy` (restricted turn, confined read), `allows_tool(name)` | `TurnEnv::restricted_mesh_turn`, `TurnEnv::allows_workflow_tool`, which names `shell` and the two routing tools today |
| `wrap_provider(built)` | `session/provider.rs` `SessionHandle::for_mesh_turn`, `mesh_turn_denied`, `routes_to_peer_node` and the use of `agent/remote/provider_host_backend.rs` `hosted_provider`. The wrap is per turn and keyed on the peer, so it belongs to the principal. Building a provider on another node is not the principal's: it is the `ProviderRoute` port below |
| `interaction_scope()` | `agent/session_actor.rs` `PeerInteractionScope` |

As compiled in task 5.1 (deviations.md DEV-39), where the code is the contract:

- `check_mutation()` is a schedule's change (what `PeerTurn::check_schedule_mutation` was) and `check_session_mutation()` a one-shot change of a session (what `PeerTurn::check_mutation` was).
- `wrap_provider(built)` is four calls, because the turn loop asks them at four places: `admit_session(self: Arc<Self>, session, context_fallback)` (the old `for_mesh_turn`/`mesh_turn_denied`; it hands the principal to the `SessionHandle`), `routes_off_host(node)` (`routes_to_peer_node`), `request_for(request)` (adds what the principal carries to the provider request, the model pass) and `wrap_provider(built, binding, context_fallback, host)` (the use of `hosted_provider`, on the built `ProviderSnapshot`, which is public with private fields and `map_provider`). Task 5.2 removes the `host: &SessionProvider` argument (deviations.md DEV-41): the mesh principal holds the mesh state it read through `host.mesh_handle()`, so the call is `wrap_provider(built, binding, context_fallback)`. `host_binding(session)` gives the binding the host's own access must allow.
- The interaction check is `open_interaction() -> Box<dyn InteractionCheck>`, whose `recheck` is the check after the interaction lock; `interaction_scope()` returns an `InteractionScope { prefix }`.
- Two principals of one origin are compared by value: `reach() -> PrincipalReach`, an opaque bit set whose bits the principal defines, and `can_control(turn: PrincipalReach)`, asked by the kernel only after `origin()` matched. No principal has `as_any`.
- `TurnPrincipal` requires `Debug`.
- `AfterCallCx::require_authority` is `async fn require_authority(&mut self) -> Result<(), AfterCallError>` (`&mut self`, so the context stays `Send` without `Sync`).
- When the mesh leaves the kernel (group 6), `SessionHandle::with_principal`, which `admit_session` calls and which is crate-private today, must become reachable from the mesh package, or `admit_session` must return what the kernel attaches; task 6.1 records the cut.

#### Stages: the hook points

Ten kernel stage types replace the ten `hooks/engine.rs` `run_*` calls in kernel files. Each is raised where the call is today. An eleventh, `SessionPrepared`, is new:

| Stage | Raised in |
|---|---|
| `SessionPrepared` | `agent/session_materializer.rs`, when a session is created in the store and before its actor exists (`prepare_new_session_with_workspace`, `create_pending_handoff_successor`). No hook handles it |
| `SessionStart` | `agent/session_materializer.rs` `finalize_session_with_index`, after registration |
| `SessionEnd` | `agent/handle/send_agent_lifecycle.rs` |
| `UserPromptSubmit` | `agent/session_actor.rs` |
| `PreToolUse`, `PermissionRequest`, `PostToolUse` | `agent/execution/tool_calls.rs` |
| `Context` | `agent/execution/transitions.rs` |
| `Stop` | `agent/execution/mod.rs` |
| `PreCompaction`, `PostCompaction` | `agent/execution/maintenance.rs` |

A stage has the fields of today's request type, and its `Outcome` the fields of today's result type, so every decision a hook can return today can still be returned. As built in task 7.1 (deviations.md DEV-68), the stage types keep the names of today's request and result types (`SessionEndRequest`/`SessionEndResult`, `PreToolUseRequest`/`PreToolUseResult`, `ContextHookRequest`/`ContextHookResult`, ...; the names in the table below are the hook points), in `extension/hook_stages.rs`; `StageOutcome::blocks` is `should_block` where the result has it. A call site whose default outcome would not mean "change nothing" asks whether the stage has a handler (`Context`: the default has no messages, so with no handler the turn sends its messages unchanged). With no handler the outcome is the default: go on and change nothing. The hooks package installs one handler per stage, and its engine keeps its session-keyed state. Hook behaviour is unchanged.

A turn raises a stage through its config's table: `AgentConfig::raise(stage)` (deviations.md DEV-69, user decision (A); D2 "Where a stage table lives"). The turn loop holds its config and no runtime handle, and needs none for a stage. A stage raised outside a turn (`SessionEnd` in `send_agent_lifecycle.rs`, the delegation stages) goes through the same table, from the runtime (`LocalAgentHandle::raise`) or from the delegator's config (`ctx.delegator.config.raise`).

The five delegation stages (`PreDelegation`, `DelegationStart`, `PostDelegation`, `DelegationFailure`, `SubagentChange`) are types below both packages (D1). The delegation package raises them and the hooks package handles them. Neither depends on the other, and no stage is named by a string. As built in task 7.2 (DEV-68) they are `PreDelegationRequest`, `DelegationStartRequest`, `PostDelegationRequest`, `DelegationFailureRequest` and `SubagentChangeRequest` with their results, `UpdatedDelegation`, `HookNotice` and `HookEventConfig`, in `querymt-agent-services` `control/delegation_stages.rs`.

Repository knowledge delivery, in the composition root, is an `Enrich` handler (D2) on the stages where `agent/repository_delivery.rs` is called today: `SessionPrepared` (`attach_policy`), `UserPromptSubmit` (`orientation_contexts`), `PostToolUse` (`index_contexts`) and `PostCompaction` (`post_compaction_contexts`). The hooks are `Decide` handlers. So delivery runs after the hooks, sees their outcome, does not run when a hook blocked, and cannot fail the action, which is what the prompt path does today (Context). `attach_policy` gets a stage of its own because it runs before the session has an actor, where `SessionStart` is not raised; its handler gets the session id from the stage and no `LocalSession`. What `orientation_contexts` takes besides the prompt (the session's tool configuration and working directory) it reads from the `LocalSession` in `StageCx` (through the session's `SessionRuntime`, `LocalSession::runtime()`, or its extension state, never through the agent's runtime: D2), and its per-turn state (`restore_state`, the delivery state on `Turn`) becomes per-session extension state (D7).

The kernel does not raise `UserPromptSubmit` on a restricted turn, because it calls neither the hook nor the delivery there today (Context). Task 7.1 records, for each other stage, whether it is raised on a restricted turn today, and keeps that.

#### Facts an extension states at install: owner rules and workspace changes in a tool segment

Added by deviations.md DEV-70 (user decision (B) on the seam). Four kernel sites read `Hooks::is_enabled()` to decide something other than running a hook. They read two predicates instead, which name no feature, are registered through `AgentRuntimeBuilder` at install and are carried in the per-config stage table next to the stage handlers (D2), so they reach the session actor, the turn, the materializer and a member's config the way the stages do. Each is named by what the extension states, not by what the kernel does with the answer:

| Predicate (what the extension states) | Read at (the surrounding condition stays exactly as it is) |
|---|---|
| "has owner rules that a turn not acting for the owner would bypass" | `agent/session_actor.rs` (the restricted-turn refusal; only on a restricted turn), `delegation/core.rs` (the peer-delegation refusal: for every external principal, before `restricted` is computed, for both the member's config and the delegator's config), and the hooks half of `agent/session_materializer.rs` `supports_restricted_cold_resume` |
| "a handler may modify the workspace while a tool segment is prepared" | `agent/execution/transitions.rs` (a read-only segment waits for the pre-turn snapshot) |

The table answers `true` when any registered predicate does; with none registered it answers `false`. The hooks extension registers both from `Hooks::is_enabled()`. The middleware check beside the restricted-turn refusal (`Middleware::supports_restricted_turns`, D5) stays as it is.

**Rule.** An extension that registers a `Decide` handler for a stage that is not raised on a restricted turn (task 7.1's record: `UserPromptSubmit`, `PostToolUse`, `Context`, `Stop`) registers the owner-rules predicate, so that a restricted turn is refused rather than skipping its decision. There is no other mechanism for it.

The worktree extension does not register the owner-rules predicate: a workspace service does not refuse a restricted prompt turn today. It registers its own cold-resume predicate (below, task 7.6).

#### `Tool::after_call` and `WaitSet`: what a finished tool call sets off

`Tool`, in `querymt-agent-services`, gets a method with a default. This breaks no implementor and moves the trait's span once.

```rust
// on `Tool`:
/// Runs after the call succeeded and its batch is ordered, before the result is stored.
async fn after_call(&self, cx: &mut dyn AfterCallCx) -> Result<Option<WaitTicket>, AfterCallError> { Ok(None) }

pub struct WaitTicket { pub id: String, pub waiter: Arc<dyn Waiter> }

pub trait Waiter: Send + Sync {
    /// One set for every ticket this waiter issued in the turn.
    fn open(&self, session_id: &str, ids: Vec<String>) -> Box<dyn WaitSet>;
}

#[async_trait]
pub trait WaitSet: Send {
    fn pending(&self) -> Vec<String>;
    fn add(&mut self, ids: Vec<String>);
    /// Resolves when the set's own policy (any or all) is met.
    /// Cancel-safe: a dropped call loses no outcome.
    async fn wait(&mut self) -> WaitReport;
    /// The bounded pass before a request: what ended since the last report.
    /// A read slower than `budget` goes on in the next call.
    async fn reconcile(&mut self, budget: Duration) -> Option<WaitReport>;
    /// What the model is told when a steer parks the waits.
    fn parked_notice(&self) -> String;
}

pub struct WaitReport { pub message: String, pub ended: Vec<String> }
```

These signatures are not compiled either; task 2.2 lands them with the stage types.

`after_call` runs where `record_tool_side_effects` runs. The tool with the name of the finished call is asked, so the kernel function matches no tool name: the `delegate` branch becomes `DelegateTool::after_call` in the delegation package, and the `write_file` branch becomes `WriteFileTool::after_call`. No `apply_patch` tool exists, so the `apply_patch` name of the branch has no successor: a non-built-in tool of that name no longer records a file artifact, and a non-built-in tool named `delegate` no longer starts a delegation (deviations.md DEV-85, user decision (A); `CHANGELOG.md` says so). It is a second method and not part of `Tool::call`, because `call` runs before the batch is ordered and its context cannot rewrite what is stored.

*Known limit (DEV-85, recorded, no code now):* `after_call` is looked up by the call's name in the turn's tool set (`ToolSet::find`), not by the target the call ran on, so a non-built-in tool that shares a built-in's name gets the built-in's `after_call`. This can occur today: MCP and provider tools are offered to the model under their bare names (`AgentConfig::bound_tool_inventory`: no server prefix), and under `ToolPolicy::ProviderOnly` a built-in does not claim its name, so an MCP or provider tool named `write_file` or `delegate` is offered and dispatched (`ToolTarget::resolve` skips the built-ins when the policy excludes them) while `record_tool_side_effects` still finds the built-in, which is in the registry under every policy. Under the policies that include built-ins the built-in claims the name and the other tool is shadowed, so no collision occurs. Open Questions has the item.

`AfterCallCx` is an object-safe trait that the kernel implements over the turn. It gives what the `delegate` branch reads and writes today:

| `AfterCallCx` gives | The branch uses it for |
|---|---|
| the call id, the result's content and error flag (writable), the stored arguments (writable) | the "blocked" answers, the disclosed execution workspace, the rewritten arguments |
| session, turn, batch and cycle ids | `PreDelegationRequest`, `DelegationRequested` |
| working directory, model, permission mode | `PreDelegationRequest` |
| the turn's `TurnPolicy`, `allows_tool(name)`, the stored origin, and `require_authority()` | the restricted-turn rules and the two `require_turn_authority` checks |
| the session's records (`querymt_agent_services::session::runtime::RuntimeContext`) | `record_delegation`, `record_artifact` |
| `emit(AgentEventKind)` | hook notices, `DelegationRequested`, `ArtifactRecorded` |
| the stage raiser (D1) | `PreDelegation` |

The roster and the workspace service are not in the context: the delegation extension builds its tool with them.

A wait is one stateful object per waiter and turn, not one object per awaited id. The kernel collects the tickets of a turn, groups them by waiter and opens one `WaitSet` for each group; a later ticket of the same waiter is added to the open set. The set then owns what the waits of a turn share today (Context): its event receiver, the lag flag, the batched journal read and the read that is still running between two passes.

| The kernel keeps (true of any wait) | The set keeps (true of a delegation) |
|---|---|
| suspending the turn, cancellation, parking the sets on a steer and injecting `parked_notice`, calling `reconcile` before each request with the pass's budget, waiting again at run end, `inject_wait_message` | matching completion events, recovery from the journal (`DelegationRecovery`, `durable_wait_outcomes`), the any/all policy, and the text of a report (`format_wait_outcome`, `format_wait_all_item`, `format_wait_all_summary`) |

`Turn::suspended_delegations` and `suspended_recovery` become a list of `Box<dyn WaitSet>` (`Turn::waits`, each set with the `Waiter` that opened it, so that a later ticket finds its set, and wrapped so that `Turn` stays `Sync`; deviations.md DEV-87); `WaitReason` and `WaitCondition` go. A wait is not persisted (Context). A set keeps which of its ids a steer parked: a later wait does not count them under its policy, they are reported one by one when reconciled and waited for under the policy at run end, as `suspended_delegations` were (DEV-87 ruling).

*Cancel-safety and its exception (deviations.md DEV-90, user decision (A)).* "A dropped call loses no outcome" stays the intended rule of `WaitSet::wait`. The exception: what an `all` wait collected before a steer is dropped, as before the split (`DelegationWaitSet` drops it when the steer parks the set; pinned by `steer_drops_what_an_all_wait_collected`). This is a defect kept for behaviour parity, not the contract; its fix is a follow-up (Open Questions). The same loss would follow when another waiter's set reports first and the kernel parks the `all` set (`select_all` drops its `wait`); that case is not reachable today, because one waiter exists (deviations.md DEV-88 (4)), and the task that adds a second waiter must make the kernel tell the set.

#### `Tool::restricted_definition`: what a restricted turn offers

`restricted_mesh_tool` names three tools and three features (Context). `Tool` gets a second method with a default:

```rust
/// The definition this tool offers on a restricted turn. `None`: it is not offered.
fn restricted_definition(&self, cx: &dyn RestrictedCx) -> Option<querymt::chat::Tool> { None }
```

On a restricted turn the kernel offers a built-in tool when the session's tool configuration allows it, the principal allows its name (`TurnPrincipal::allows_tool`) and the tool returns a definition. `shell` returns its normal definition and `read_tool` its confined one. `delegate` returns the rewritten one, or `None` when a workspace service exists or no local member without isolation is left; that logic moves to the delegation package with the tool. The rule that an MCP or provider tool of the same name is never substituted stays in the kernel: only built-in tools are asked.

The confined read itself stays in the kernel (it uses `agent/file_proxy.rs`). On a restricted turn the kernel serves a call of an offered built-in tool that is read-only and requires the filesystem capability with the confined read, and never with the tool's own `call` (task 5.1, deviations.md DEV-40). Of the tools the mesh principal allows on a restricted turn (`shell`, `read_tool`, `delegate`), that is `read_tool` only, as before. `DelegateTool` learns whether a workspace service exists from a flag that `AgentConfigBuilder::with_workspace_service` sets; with the delegation package the tool gets it as a constructor argument.

#### `SessionTools` (list): tools bound to one session

`bind(cx)` returns the tools a provider adds for that session; it replaces the skill branch of `build_tool_set`. `offered(cx, tools)` is called with the tools a request offers; it replaces `announce_skill_problems`. The order is contribution order (D2). The roster listing needs no port: it is part of the `delegate` tool's own definition. One provider may replace the prompt text before it is stored (`PromptExpansion`, below); nothing else contributes prompt text.

As decided on deviations.md DEV-78 (user decision (A)):

- **Both members are synchronous and take `&SessionToolsCx<'_>`**, a kernel struct that gives facts, not the runtime: the session id, the working directory, the MCP tool state, the turn's `ToolConfig`, and `ext` / `ext_or_insert_with` over the session's per-session map (D7). It has no `&SessionRuntime` in its public fields or methods. A fact the skills code needs beyond these gets an accessor of its own, named under task 7.4 (known at the decision: the two span fields `skill_refresh_us` and `skill_refresh_entries` that `announce_skill_problems` records on the turn's collect span). `build_tool_set` stays synchronous, with its five callers (`session_actor.rs`, `session_tool_inventory.rs`, `test_utils/fixtures.rs` twice, `execution_tests.rs`), none of which needs an actor. *As built (task 7.4, deviations.md DEV-111, accepted):* `build_tool_set` takes the session id as well (the context needs it; no caller gained an await or an actor), and the context's accessors beyond the list above are `is_live`, `record_collect_span` (the two span fields), `emitter()` (an owned `SessionEmitter` for a watch task, whose `commands_changed` appends the built-ins), `workspace_manager()` and `has_workspace_service()`.
- **The problem notice.** `offered` emits `SkillProblemsChanged` today through `config.emit_event(session_id, ..)`. After the change the context offers the emit: `SessionToolsCx::emit(AgentEventKind)` makes that same call on the turn's config, so the event goes to the same sink for a root, a member and a lazily installed handle, and the callers without an actor keep theirs. The event, the de-duplication by the hash of the problem list (now the provider's entry in the per-session map, in place of `SessionRuntime::announced_skill_problems`) and the place in the turn (where `announce_skill_problems` runs) are unchanged. User decision (deviations.md DEV-78, verbatim): "DEV-78 EMIT: keep cx.emit. It takes the event only; the session id is the context's, so a provider cannot emit for another session. No sink is held at install."
- **Where the list lives.** On the config, like the stage table (D2, "Where a stage table lives").
- **Unchanged behaviour, shown by named tests under task 7.4:** the `querymt/session/tools` answer lists the skill tool as before; `build_tool_set` stays synchronous with its five callers. A member with skills configured is offered the skill tool (today `delegation/member.rs` `with_skill_catalog`), and keeps it after tasks 7.4 and 7.8 (the Verify of 7.8 and 8.4).

#### `PromptExpansion` (single): the prompt text a slash command becomes

Added by deviations.md DEV-80 (user decision (C)). Slash expansion rewrites the user's prompt text and the steering check refuses a command sent as a steer; neither fits a stage (`UserPromptSubmitResult` has no field that replaces the prompt, and that stage is not raised on a restricted turn), so they are one single port with one provider, the skills extension. It is synchronous, takes the context of `SessionTools` (`SessionToolsCx`, above) and is carried on the config like the stage table (D2).

| Member | Called | Replaces |
|---|---|---|
| `expand(cx, text) -> Expansion { text, record: Option<SlashCommandRecord> }` | in the prompt path, not on a restricted turn; after the built-in parse (`/compact`, `/worktree`, in `querymt-agent-core`); before `UserPromptSubmit` is raised, so a hook sees the expanded text; the stored record is of the command that ran | `slash_commands::try_expand` and the `SlashCommandRecord` built from the registry in `agent/session_actor.rs` |
| `reject_steered(cx, text) -> Result<(), SteerRejection>` | in the mailbox handler of a steer, after the built-in check, on restricted turns too | `expander::reject_steered_command` |

A turn expands with the commands it started with. Without a provider, text is not expanded and nothing is rejected. `SlashCommandRecord` is already below the kernel (`querymt-agent-protocol-types` `events.rs`). The rejection is a kernel error type, so `From<SteeredCommandError> for AgentError` leaves `error.rs` (orphan rule) and the kernel converts its own type into `AgentError` with the same message text as today. Where a context is built outside a turn (the mailbox handler), task 7.4 records where each of its fields comes from.

#### `CommandCatalog` (list): the commands a session advertises

Added by deviations.md DEV-80 (user decision (C)). `advertised(cx) -> Vec<AvailableCommand>` gives a provider's commands for a session, and the provider signals a change after its registry changed (the watch or a reload); the names follow the code, as for the other ports (D2). The kernel appends the built-ins it holds in `querymt-agent-core` and keeps sending the `AvailableCommandsUpdate` to the client, as `agent/handle/core.rs` does today. The skills extension owns the registry, its file watch (per session and global; the global one is its `start`, D2) and the reload. A session advertises exactly the commands it expands: the test of task 7.4 asserts that every advertised command expands in that session and that a reload changes both together. *As built (task 7.4, deviations.md DEV-111, accepted):* the change signal is two members besides `advertised`: `opened(cx)`, called by the materializer once the session's runtime exists (the provider resolves the session's commands and starts its folder watch), and async `reload(cx)`, called by the session actor on `ReloadSlashCommands`; a provider announces a changed list through `SessionToolsCx::emitter()`.

#### MCP skill discovery stays with the MCP connections

By deviations.md DEV-80 (user decision (C)), no observer port: `McpSkill` holds an `rmcp` peer, so it cannot go to `querymt-agent-core`, and the discovery is called from the kernel's connection code (`agent/core.rs`, `agent/protocol.rs`, `elicitation.rs`). `McpSkill`, `discover_server_skills`, `discover_with_timeout`, `is_skill_server`, `server_name_is_eligible`, `filter_listed_skills`, `sanitize_description` and the constants they use become kernel MCP code with their tests (D1, skills row). The loaders stay in skills and read the kernel's type.

#### `SessionPlacement` (single): where a session lives

Placing a new or a loaded session is one question. Placing a fork is two, with a write to the session store between them (Context). The port has one call for each step:

| Call | Asked | Replaces in `agent/session_materializer.rs` |
|---|---|---|
| `place_new` | when a session is created | `resolve_new_session_workspace` and the worktree part of `prepare_new_session_with_workspace` |
| `place_loaded` | when a session's actor is built | `resolve_existing_workspace` and the placement part of `materialize_session_actor`: readiness, ownership, the activity lease and the mutation gate |
| `plan_fork` | before the store copies the session | `plan_fork_isolation` |
| `commit_fork` | after the copy | `execute_fork_isolation` and `finalize_fork_isolation` |
| `release` | when a later step of the preparation fails | `release_unstarted_workspace` |

Each call answers with a placement (the working directory, the execution mode, the gate and lease the session runs under, and the metadata of the response) or refuses, and a refusal fails the request as `worktree_error_to_acp` does today. The gate and lease types are in `querymt_agent_services::worktree`, below the kernel, so the kernel can hold them without naming the worktree package. Without a provider a session lives in the directory it was asked for.

The kernel keeps the order of the steps and the durable pending intent, because they are writes to the session store. It offers the worktree package two things in return: `complete_pending_placement(session_id)`, which the worktree methods call where they call `recover_pending_fork` today, and the pending-session steps a handoff successor uses (create with an intent, publish, discard, roll back). Task 7.6 lists each function of the materializer that names the workspace service, with the side of the port it ends on.

It is a port and not a stage because it decides and can fail.

#### Built-in command handler (single per `Builtin`): designed, not built (deviations.md DEV-83, user decision "PROMPT SEAM", 2026-12-18)

Built when task 8.1 is redone after 7.9, not before. `SendAgent::prompt` answers `/worktree` today by calling `handle_native_worktree_prompt`, which lives in `agent/handle/ext_worktree_ops.rs`; after the move the kernel may not name the worktree package, and no other port answers a prompt (`PromptExpansion` replaces text inside the turn, `UserPromptSubmit` cannot return a response with meta, `CommandCatalog` advertises only, `session/prompt` is not a router method). The port:

1. The kernel parses (`Builtin::parse`, in `querymt-agent-core`) and calls the handler registered for that `Builtin` where `SendAgent::prompt` calls `handle_native_worktree_prompt` today: before `ensure_writable`, without an actor. The handler gets the parsed invocation and the request and returns the `PromptResponse` (`_meta` and event tip as today).
2. One handler per `Builtin`; a second registration is an install error. `Compact` has no handler and stays kernel code. The refusals of `/worktree` on a turn, a queue and a steer stay in the kernel's parse, unchanged.
3. The handler keeps today's checks in today's order: local session, previous owner, archived workspace for mutating commands (listed under task 8.1).
4. With no handler registered every `/worktree` prompt gets `workspace_service_unavailable` as a transient reply (a successful turn carrying the error, its output an ephemeral event, nothing journaled); no production composition lacks the handler (amended by the user's decision (a) on deviations.md DEV-123; the pinning test is named under task 8.1).

Nothing of this exists in the code; the Open Question "Built-in commands of an extension" keeps the one remaining item.

**`SessionPlacement` has no provider yet** (deviations.md DEV-81, user decision (C) of 2026-12-18: "The SessionPlacement port is deferred, not dropped."). The reason, as the user gave it: the worktree engine is in `querymt-agent-services`, below the kernel, so task 8.1 can only take the glue out of the kernel (`agent/handle/ext_worktree_ops.rs`, converted as D3 says); delegation and dotagents wait behind it. Until task 8.11 ("placement behind the port"), the placement code stays in `agent/session_materializer.rs` as it is: the order of session creation is unchanged, the kernel makes no port call and `Placement` gets no new field. Task 8.11 puts it behind the port with the design recorded in DEV-81 (A') (`bind_new` after the session row, the pending intent and the workspace view on `Placement`, the intent on `ForkPlan`, and an `in_managed_checkout` query so the refusal order of a load does not change), which changes the table above; D1's worktree row (the worktree half of the materializer) is reached by that task. It starts only on the user's word, after the measurements of 8.3.

#### Restricted cold resume: a fact stated at install

`supports_restricted_cold_resume` is true when hooks are disabled, there are no MCP servers, the session MCP attachment source is statically empty and there is no workspace service (Context). The MCP half is kernel state. The hooks half is the owner-rules predicate of the hooks extension (above, deviations.md DEV-70; registered before task 8.2). The worktree extension registers its own predicate at install, `b.restricted_cold_resume(|| …)`, in task 7.6, and the kernel's function is the conjunction of its own half, "no owner rules" and the registered cold-resume predicates. The mesh keeps asking the kernel.

#### `ModelSelection` (single): a model id that is not a plain `<provider>/<model>`

`apply_model_selection` keeps parsing the id, the current-binding shortcut and `apply_model_binding`. It asks the port once, before the shortcut, and gets one answer:

```rust
#[must_use]
#[non_exhaustive]
pub enum SelectionAnswer {
    NotMine,
    Bind(ModelBinding),
    Reject(SelectionRejection),
}
```

A selection carries the provider, the model part of the id, whether the current-binding shortcut applies to it, whether the node is this one (`SessionActor::is_local_node`) and whether the pair is the agent's own configured model (`SessionProvider::is_profile_model`). One call replaces the two places that name recipes today, without a rule about the order of two calls:

| The providers package | Replaces |
|---|---|
| binds a recipe id, whatever the current binding is | `querymt_recipes::document::parse_model_selector` and `SessionActor::apply_recipe_selection`, which run before the shortcut |
| binds a cached file to its default recipe, only when the shortcut does not apply | the branch after the shortcut (`RecipeService::default_recipe_for`) |

A binding is the reported model id and the parameters. The kernel adds the system prompt and the reasoning effort to the parameters, as `apply_recipe_selection` does today. A second method, `owns(model)`, replaces the `recipe:` prefix test of `session/recipes.rs` `reported_model_id`; the function stays in the kernel for `agent/handle/core.rs`, `announce_reported_window` and the `provider_changed` event, and asks the port. With no provider of the port, every id is handled as `<provider>/<model>`.

**The port also answers for a provider name it added** (amended by 7.12, deviations.md DEV-126 (a)). A third method, `pinned_artifact_of(provider) -> Option<String>` (default `None`), returns the pinned artifact a host-added provider name stands for. The kernel's `SessionProvider` asks it in two places that are not a model selection: when a session's provider no longer resolves it names the artifact whose trust was withdrawn in the error text (`explain_pinned_failure`), and it keeps the mesh fallback away from such a provider (`withdrawn_pin`). The check that the name is no longer registered (`plugin_registry.added_provider(..).is_none()`) stays in the kernel. This is not a new port: the question has the same provider and the same subject as `select` and `owns` (a model the extension's recipes made), it is asked of the same single provider, and it needs no separate lifecycle, so it is a member with a default of the port the extension already provides. The provider is built before the runtime and cloned into members, so it holds the port in one slot of its own, shared by its clones like the route's, which the extension fills at install (`set_model_selection`). A runtime without the extension has no slot filled and no provider is withdrawn.

`AgentError::RecipeRejected` is renamed `AgentError::ModelSelectionRejected`. It keeps its mapping to an invalid-params error with `data.error` and `data.message`; the error values (`recipe_not_downloaded`, `recipe_local_only` and the others) are produced in the providers package. `AgentError` is the wire error of mesh session replies (Context), so the variant is renamed in the commit that redefines the session wire messages (D8 G2), not with this seam.

#### `ProviderRoute` (single): a provider that runs on another node

Added by deviations.md DEV-41 (user decision (a)); task 5.2 compiles it. The kernel builds a session's provider in `session/provider.rs`; when the binding names another node, or the local build misses and mesh fallback is on, the provider runs on a peer, which only the mesh can reach. The mesh provides the port; with no provider every node is this one and nothing falls back.

| Member | Replaces in `session/provider.rs` |
|---|---|
| `is_local_node(node: Option<&str>) -> bool` | the node test of `build_provider_snapshot_with_route` (`explicitly_local`) and of `SessionActor::is_local_node` |
| `async build_on_node(&ProviderRequest) -> Option<SessionResult<ProviderSnapshot>>` | the pinned-node route (`MeshChatProvider::from_node_id`); `None` when the request's node is this one |
| `async fallback(&ProviderRequest, local_error) -> Option<SessionResult<ProviderSnapshot>>` | the mesh fallback after a local miss; the port owns the fallback flag (`allow_mesh_fallback`, `set_mesh_fallback`, `with_mesh_fallback`) |

The fields and setters `mesh`, `with_mesh`, `set_mesh`, `mesh_handle` and the fallback flag of `SessionProvider` become mesh extension state. `ProviderSnapshot::{remote, from_remote_contract, contract_info, quota_inputs}`, `system_tokens` and `ProviderQuotaInputs` move to the mesh's provider type, which reaches the snapshot through `map_provider`. `create_peer_session` was listed for the port in the decision; its callers are all mesh files (`agent/remote/node_manager.rs`, `agent/handle/remote_connect.rs`), so the kernel does not ask it: task 5.2 makes it an ungated kernel method of `SessionProvider` that the mesh calls (or, if its argument stays a mesh type, a member of the port that the mesh implements over the kernel's store), whichever leaves 0 gated sites; the task records which. The names of the members may follow the code, as for the other ports (D2).

#### `ModelSource` (list): the models a session can be offered

The trait is in the kernel because the mesh and the providers package may not depend on each other (D1). The providers package asks the list when it builds the model list, and the mesh contributes the models of its peers. It replaces the `cfg(feature = "remote")` functions in `model_inventory.rs` and the mesh handle that `ModelInventory` holds.

The narrow form of phase 2, `models() -> Vec<SourcedModel>`, could carry no availability, and running it beside the remote listing would list the peers twice, so task 6.1 replaced it (deviations.md DEV-41, user decision (b)). The wide form:

| Member | What it answers |
|---|---|
| `epoch() -> u64` | changes whenever what a pass reads changes (a mesh was joined, replaced or left) |
| `withdrawals() -> u64` | counts the times the models the source published became invalid (the mesh was left, or replaced by another node's) |
| `force_refresh()` | the next pass asks again: results the source shares between runtimes or cached before the call are not reused, even if a pass is in flight (the inventory calls it from `invalidate_remote` and `invalidate_all`) |
| `async refresh(RefreshBudget) -> Option<SourceRefresh>` | one pass within the budget (`node_timeout`, `total_timeout`, `concurrency`, which stay settings of the model package). `SourceRefresh` has the models (`SourcedModel`: id, label, source, provider, model, node id and label, family, quant), the reachability of each node (`RemoteModelAvailability`, moved to the kernel's `extension` and re-exported by `model_inventory`), `timeout_count`, `node_count`, `complete` and the `epoch` the pass started under. `None`: the epoch changed during the pass |

The source owns what it knows of its nodes: the per-peer catalog cache with its five-minute grace for a peer that stops answering, the scopes it asks in, the time each node may take, and the pass that all runtimes of a process share for one second. The model package (`ModelInventory`) keeps the published snapshot, the staleness rule, the debounce and the update notifications. **The epoch contract:** the inventory drops a pass whose source epoch moved before the inventory stored it, and reads `withdrawals` before it stores and on each `get_snapshot`, under one lock with the snapshot it checks; a source moves its epoch before it counts a withdrawal, so a withdrawal read before the epoch check is one that check sees, and one counted after it drops the stored snapshot at the next read; when the sum changed it drops the remote snapshot at once and the next pass rebuilds it, where a bare epoch change (the same node joins again) keeps the last published models visible until the next pass replaces them, as before. The inventory sums `timeout_count` and `node_count` over its sources and the pass is incomplete when any source's is. `querymt/models` meta (`stale`, `remote_timeout_count`, `remote_node_count`, `remote_node_availability`) is computed from these as it was. The mesh registers `MeshModelSource` with `b.ports().model_source`, and that list port is the one registration path: `install_extensions` (`extension/runtime.rs`) adds each source of the installed list to the runtime's inventory, in list order, after the local ones (deviations.md DEV-64). Nothing else adds a source in production code. A build of the inventory with no source has only the local models.

The other direction, the mesh reading the local inventory (the local snapshot entries, a local refresh it waits for, update subscriptions, invalidation), gets one kernel port of its own, provided by the in-place models extension and returned as a trait object (deviations.md DEV-59 (d), user decision d2 of 2026-12-16, task 11.4). It is not a `ModelSource` member. It is the trait `LocalModels` (`extension/local_models.rs`), implemented by the models extension (`LocalModelsPort` in `agent/handle/ext_models.rs`, over the `ModelInventory` and the `OAuthService` of the node), and replaces `LocalAgentHandle::model_inventory()` as the mesh's way to the inventory. Five members, each with the production call it serves (no `add_source`: a source is registered through the `model_source` list port, see above; DEV-64): `local_snapshot_entries_blocking` (`ext_mesh.rs` `local_catalog`, `provider_catalog_backend.rs`); `ensure_local_refresh` (`remote_setup.rs`; the mesh drops the returned handle, so the port neither returns it nor waits, no behaviour change); `subscribe_updates` (`access/watchers.rs`); `invalidate_remote` (`handle/remote_mesh.rs`, the peer-event loop); `provider_accounts` (`access/account_usage.rs`; the user's list did not name it, but it is the one production call into the account service, DEV-64). A sixth member since task 8.7 (deviations.md DEV-133, user decision (a)), whose caller is not the mesh: `models_or_refresh` (the models of the node and its peers; when there are none, waits for a refresh, then lists the local models directly), asked by the delegate-model check of the profile code (`querymt-agent`, today `agent/handle/ext_profiles.rs`), which cannot name `ModelInventory` once it moves; so the port is no longer only what the mesh calls. A runtime without the models extension answers it with `NoLocalModels` (no models), so the check refuses every delegate model except the configured one. **`invalidate_remote` stays a port member:** the mesh's `ModelSource` cannot express it with the same behaviour. `ModelInventory::invalidate_remote` calls `force_refresh` on every source, which `ModelSource` has, but it also clears the inventory's own `remote_updated_at` and `last_triggered_at` (the staleness and the debounce), sets `refresh_requested_after_current` when a refresh is running and then triggers a refresh; those are inventory state that no source reaches, and a source that only moved its epoch would leave the snapshot fresh until the next scheduled pass. `ModelEntry`, `RecipeSummary` (and its parts) and `ProviderAccountStatus`/`ProviderAccountState` are plain data in `querymt-agent-protocol-types` (`models.rs`); `model_registry` and `auth::service` re-export them for the runtime's own paths.

### D7. `SessionActor` handles session work only

Target message set, 32 of today's 60: `Prompt`, `SubmitSessionInput`, `DiscardQueuedInput`, `Cancel`, `PromptFinished`, `RunPhaseChanged`, `ScheduledPrompt`, `Shutdown`, `ShutdownForDelete`, `GetRuntimeStatus`, `GetRuntime`, `GetSessionControl`, `SessionDeliveryBarrier`, `SetMode`/`GetMode`, `SetLlmConfig`/`GetLlmConfig`/`SetSessionModel`/`SetProvider`, `SetReasoningEffort`/`GetReasoningEffort`, the five tool-policy messages, the three interaction messages, `Undo`, `Redo` and `SetPlanningContext`.

| Leaves the actor | Goes to |
|---|---|
| `SubscribeEvents`, `SubscribePeerEvents`, `UnsubscribeEvents`, `UnsubscribePeerEvents`, `VerifyAttachment`, `VerifyPeerAttachment`, `PeerShutdown`, `GetPeerLlmConfig`, `GetPeerFileIndex`, `ReadPeerFile`, `SeedPeerRun`, `PeerInteraction<_>` wrappers, fields `mesh` and `relay_forwarder_handles`, the link case in `on_link_died` | mesh gateway (D8) |
| `apply_recipe_selection` and the recipe branches of `apply_model_selection` (functions, not messages) | providers package, through the `ModelSelection` port (D6) |
| `GetSessionSlashRegistry`, `ReloadSlashCommands` | skills package, as per-session extension state in the runtime's per-session map (the turn expands with it; rule below) |
| `GetFileIndex`, `ReadRemoteFile`, `GetHistory`, `GetUserPrompts`, `GetEventStream*`, `GetSessionLimits`, `GetToolInventory`, `ProbeToolConfig` | plain reads on `LocalSession` that do not need the mailbox (they read the journal, the store or shared state) |
| `ExtMethod`, `ExtNotification` | removed. Both handlers ignore their message and answer a constant, and only two tests of `agent/session_actor.rs` send them |

`Undo` and `Redo` stay messages of the actor. Snapshots and undo are kernel code (D1) and both messages are served to peers (D9). How an undo is ordered against a running turn is left as it is (Context). `SetPlanningContext` stays too: it rewrites the session's stored LLM configuration, and delegation sends it to local and remote sessions (`delegation/core.rs`).

Per-session extension state is typed, and there are two maps of it (deviations.md DEV-78, user decision (A)):

- **The runtime's map.** `SessionRuntime` holds a `TypeMap` (D2) of `Arc<T>` values, reached through `SessionToolsCx::ext::<T>()` / `ext_or_insert_with::<T>(init)` (D6) and dropped with the `SessionRuntime`. A session's handle reaches the same map through `LocalSession::runtime()`. The skill grants, the hash of the announced skill problems and the slash registry of a session (with its project root, its watch and the announced catalog; today the `SessionRuntime` fields `skill_grants`, `announced_skill_problems`, `slash_registry`, `slash_project_root`, `slash_watch`, `announced_slash_commands`) are such values.
- **`LocalSession`'s map.** `LocalSession::ext::<T>()` returns the session's `Arc<T>` if there is one, and `LocalSession::ext_or_insert_with::<T>(init)` creates it on first use; it lives as long as the session's handle. The mesh's `GatewaySlot` is such a value.
- **Rule.** State that a turn, or a caller without an actor (`session_tool_inventory.rs`, the test fixtures), reads lives in the runtime's map. State that another extension reads from the handle without the mailbox lives on `LocalSession`. No state is in both. The delivery state of repository knowledge is placed by this rule in task 7.3.
- **A live actor's `SessionRuntime` is never replaced** (checked at `a4b657ff6` for the whole runtime package, and the mesh): the one production `SessionRuntime::new` is in `SessionMaterializer::materialize_session_actor` (`agent/session_materializer.rs`), which builds the runtime and passes it to `SessionActor::new`; `SessionActor::runtime` is assigned nowhere else in production code (every `.runtime = SessionRuntime::new(..)` is in test code: `execution_tests.rs`, `execution/tool_calls.rs` and `execution/maintenance.rs` test modules), and the registry stores the actor and its `LocalSession`, not a runtime. So the runtime's map lives exactly as long as the actor; a session loaded again gets a new actor and a new, empty map, as the `SessionRuntime` fields do today.

There is no message that runs a closure inside the actor. A closure with access to the session's state would let a feature rebuild, untyped, the coupling this change removes.

### D8. SessionGateway: the remote identity of a session

This is the part to prove first. Findings it rests on:

- kameo's remote traits carry only string constants. Inbound dispatch is `querymt_remote::mesh_ingress::InboundRouter`, keyed by actor id (`agent/remote/remote_actor_impl.rs` `route`, `session_route`). Outbound, `querymt_remote::request_timeout::ask` sends the actor's and the message's `REMOTE_ID` and the actor id.
- Three things still need a real remote actor type: `querymt_remote::MeshHandle::start_register_actor` takes `ActorRef<A>` with `A: RemoteActor`; consumers hold `RemoteActorRef<SessionActor>` (`agent/remote/actor_ref.rs` `RemoteSession`); and the routes require `SessionActor: Message<W>`.
- The session actor's numeric id is on the wire (`agent/remote/node_manager.rs` `handoff_for_local_actor`) and is the attachment identity (`agent/session_registry.rs`).
- No behaviour depends on a subscription passing through the session's mailbox. Event order comes from the shared per-session stream (`querymt_agent_services::event_sink::EventSink::session_stream`), the turn runs in a detached task, `agent/remote/event_forwarder.rs` `EventForwarder::start_with_policy` subscribes to the fanout before the subscription is acknowledged, and backfill overlap is deduplicated by source sequence (`agent/remote/event_relay.rs`). The only actor state the handler reads is the `workspace_index_ready` catch-up, which runs only for an unguarded subscription that no production path sends.

```mermaid
sequenceDiagram
  participant P as Peer node
  participant R as InboundRouter (owner)
  participant G as SessionGateway (mesh package)
  participant S as LocalSession (kernel)
  participant F as Event fanout
  Note over G,S: created together when the session is registered
  P->>R: Ask querymt::SessionActor / querymt::session::Subscribe
  R->>G: route closure (peer grant checked)
  G->>S: is_alive?
  G->>F: subscribe (new forwarder), then drop the old one
  G-->>P: ok (delivery installed)
  P->>R: Ask querymt::session::Prompt
  R->>G: route closure
  G->>S: prompt(request, TurnAuthority::External(peer turn))
  S-->>P: reply, with delivery certainty
  S--)G: session stopped
  G->>R: withdraw routes, deregister names, stop
```

**G1. Identity.** `SessionGateway` is an actor in the mesh package with `RemoteActor::REMOTE_ID = "querymt::SessionActor"`. References handed to peers, the router key and the published names all use the gateway's actor id. These three switch in one commit.

**G2. Message ids.** Every session message gets the id `querymt::session::<Name>` (today `querymt::<Name>`). A mixed pair of nodes then fails with "unknown message", which `mesh-actor-references` already reports as an incompatible build (specs/mesh-actor-references, "Session messages from older builds are not served"). `querymt::EventRelayActor`, `querymt::RelayedEvent` and `querymt::RelayLagged` keep their ids. The same commit renames `AgentError::RecipeRejected` (D6), because `AgentError` is the wire error of session replies.

**G3. Wire types.** The mesh package defines `wire::{Prompt, SubmitInput, Cancel, Undo, Redo, SetPlanningContext, …}` with serde and the ids. Every session message a peer can send today has a wire type, with the access its route has today; task 4.5 lists them against `register_session_routes`. Kernel messages lose `Serialize`/`Deserialize`, `agent/messages.rs` `ForSession`, the `pass: Option<ModelPass>` fields, and the `#[serde(skip)] authority` fields. "Authority is never taken from the wire" then holds by construction: a kernel message cannot be decoded. `wire::Subscribe` carries a required relay reference and name; `after_source_seq` and the name-only form are gone (specs/remote-session-sync, "A subscription names its relay directly").

**G4. What the gateway owns.** The routes of `register_session_routes`, the forwarder map, the `MeshHandle`, the subscription handlers, `PeerTurn` construction, the LLM-config redaction of `GetPeerLlmConfig`, and the shareable-path check of the file routes (`agent/file_proxy.rs`). `agent/session_registry.rs` `SessionExports` and `LocalSessionExport` become state of the mesh extension, which owns the gateways (G10).

**G5. Calls do not pass through the gateway's mailbox.** A route closure calls `LocalSession` directly, as `remote_actor_impl.rs` `ask_local` calls the session actor today. Only the forwarder map is changed through the gateway's mailbox.

**G6. Lifetime.** One gateway per exported session. When a mesh is set, the gateway is created synchronously in the `SessionObserver::session_registered` callback, so the node manager can read its id for the handoff straight after registration. The callback runs under the registry mutex, as the export does today: it does not await and does not call the registry. The gateway watches the session's shutdown one way and then withdraws its routes, deregisters its names and stops. It is not linked with `ActorRef::link`: `SessionActor::on_link_died` stops the session when a linked actor dies abnormally, which the test `only_observer_link_failures_are_isolated` asserts for unrelated actors.

**G7. Liveness before every call.** Each route closure checks that the session is alive and answers "actor not running", not delivered, otherwise (specs/mesh-actor-references, "A session reference ends with its session"). This covers the time between the session stopping and the gateway's withdrawal.

**G8. Delivery certainty.** `LocalSession` exposes calls with a mailbox timeout and a reply timeout and a typed error that separates "not running", "not delivered", "outcome unknown" and a handler error, so `remote_actor_impl.rs` `ask_local`'s mapping to `SharingRejection` is kept exactly.

**G9. Subscription replacement.** The new forwarder subscribes to the fanout before the old one is dropped (specs/remote-session-sync, "Replacing a subscription loses no events").

**G10. Publication follows the mesh, not only registration.** The observer is told of every local session that is registered or removed, whether or not a mesh exists. The mesh extension keeps that set and does what `SessionExports` does today (Context): it creates and publishes a gateway for each session when a mesh is set, withdraws them when the mesh is replaced by another export runtime, publishes them to a scope that is joined later, and does not publish again what a scope already holds (specs/mesh-actor-references, "A session is served to peers whenever its node is in a mesh"). `PreparedSession::register_in_dht` is `true` at each of its six production sites and is removed. `SessionMaterializer` loses its mesh handle with `set_mesh`, `clear_mesh` and `mesh()`, and `SessionActor::with_mesh` goes with the actor's `mesh` field.

**G11. The node manager uses the runtime, not copies of its parts.** `agent/remote/node_manager.rs` builds a `SessionMaterializer` of its own and resolves profile and delegate handles through the profile host (Context). It uses the runtime's materializer and the `SessionHost` list (D3) instead, and, for a peer's delegate-model requests, calls the owner runtime's method table with the `NoForward` marker (D3, point 5), and `handoff_for_local_actor` returns the gateway's reference in place of `into_remote_ref` on the session actor.

**What stays in the kernel:** `SessionDeliveryBarrier` (it publishes a marker in the session's own sequence and is unrelated to subscriptions), the interaction handlers (they read the running turn; their peer scoping goes through `TurnPrincipal::interaction_scope`), and a `shutdown(authority)` that replaces `PeerShutdown`.

**Test seams.** The test-only route registration in `SessionActor::on_start` and `EventRelayActor::on_start` is removed. The mesh test fixture composes the mesh extension, whose observer creates gateways as in production.

**Alternatives considered:**
- *A marker type with no actor.* Rejected: registration needs a live `ActorRef<A: RemoteActor>`; avoiding it means using kameo internals.
- *`impl RemoteActor for SessionActor` in the kernel behind a feature.* Rejected: it brings `kameo/remote` and libp2p into the kernel build and leaves the peer messages, the mesh fields and the wire types in the actor.
- *A gateway that outlives its session and loads it on demand.* Deferred: it changes when a reference goes stale, which `mesh-actor-references` specifies.

### D9. `SessionEndpoint` replaces `SessionActorRef`

`agent/remote/actor_ref.rs` `SessionActorRef` is an enum with a `cfg(feature = "remote")` variant and 63 gated sites. It becomes an object-safe kernel trait with the operations both sides support (prompt, input, cancel, mode, model, history and event chunks, interactions, runtime status, delivery barrier, undo, redo, planning context, shutdown). Task 5.4 lists every method of `SessionActorRef` that has a remote arm today and checks that each is on the trait. `LocalSession` implements it in the kernel; `RemoteSession` implements it in the mesh package over `wire::*`.

Operations that only a local session has (`runtime()`, `tool_inventory()`, `ext::<T>()`) are on `LocalSession` only, which removes arms that today return an error for the remote variant.

The registry stores `Arc<dyn SessionEndpoint>` plus, for local sessions, the `LocalSession`. Remote attachments (`InstalledRemoteAttachment`, `PreparedRemoteAttachment`, the connect gates and cooldowns in `agent/handle/remote_connect.rs`) are mesh extension state keyed by session id; the kernel registry asks the registered `EndpointResolver` for a session it does not host.

### D10. Configuration stays one data package

`querymt-agent-config` holds every section type (`config/single.rs` `SingleAgentConfig`, `config/quorum.rs` `QuorumConfig`, `config/mesh.rs` `MeshTomlConfig`, hooks, dotagents and middleware entries), loading, validation and the JSON schema, exactly as now. It depends on no kernel or feature package; types it uses from them today (`agent/core.rs` `ToolPolicy`, `ToolConfig`, `SnapshotPolicy`, `agent/mcp.rs` `validate_mcp_server`, the `skills`, `hooks`, `dotagents` and `worktree` config types) move into it or below it first, following the "Definitions that move down" table of `split-agent-runtime-crate` D3.

The composition root passes each extension its typed section. A `[mesh]` section in a build without the mesh package is handled by the root the way the runtime handles it today (specs/agent-extensions, scenario "Mesh section in a build without the mesh feature").

**Alternative considered:** extensions claim top-level sections at load time and the schema is assembled from them. Rejected for this change: `deny_unknown_fields` errors and the published schema would change, and the proposal keeps configuration behaviour fixed.

### D11. Event projection stays in the ACP package

`AgentEventKind` and the journal stay as they are. `acp/shared.rs` `AcpLiveEventTranslator` and the replay functions move to `querymt-agent-acp` whole and keep matching event kinds.

- `AgentEventKind` is a closed enum of `querymt-agent-protocol-types`. Matching one of its variants is a dependency on that package, not on a feature package.
- Going by their names, 37 of the 42 kinds the translator matches belong to no feature.
- The translator keeps per-connection delegation state (`delegation_updates`, `announced_children`, `referenced_tool_calls`, `delegate_stages`). A projector registered per kind would have to keep that state where the kernel or the ACP package names delegation.
- ACP production code names a feature module once. Task 9.2 cuts that reference.

The guard for the move is the existing translator tests, which move with the code (`acp/shared.rs` `tests` and `session_update_tests`, `acp/subagent_updates_tests.rs`, `acp/cursor_updates_tests.rs`, `acp/session_core_conformance.rs`), plus one new replay comparison. No recorded journal exists in the repository today, so task 9.1 records one from a scripted session that covers every event kind the translator matches, stores its update sequence, and compares against it after the move.

**Alternative considered:** *a projector per event kind, registered by the package that owns the kind* (the first draft of this design). Rejected for the reasons above.

### D12. Tests

- Tests move with their file and stay unit tests of the package that receives the file.
- A test that needs a package its own does not depend on moves to the lowest package that sees everything it uses; if that is no feature package, it becomes an integration test in `crates/agent/tests/it/`, next to the existing ones (`lan_mesh_capabilities.rs`, `dotagents_runtime_e2e_test.rs`).
- `test_utils/` becomes `querymt-agent-testkit`, a normal package used as a dev-dependency, so helper code is compiled once and not as part of each package's test build. Feature-specific fixtures (`agent/remote/test_helpers.rs`) stay with their feature behind its `test-support` feature. When the testkit is created is decided when steering step 7 is reached (deviations.md DEV-60, user decision (a) of 2026-12-16; task 9.5); until then `test_utils/` and the fixtures stay behind the runtime's `test-support`.
- Every package's dev-dependency on the runtime (the kernel later) enables the same feature list as the root's test build (`test-support`, `api`, `plugin-loaders`, `oauth`), so the runtime library is built once for all test aliases (deviations.md DEV-60, task 11.7). The measure of test-code cuts is the number of runtime library builds per edit, not the number of gated lines.
- The recipe tests that start a session (`session/recipes.rs` `select_tests` and `cached_tests`) move with their file to the providers package and keep their assertions. They are the guard for the `ModelSelection` port.
- `crates/agent/src/runtime_tests/` (about 20k lines) tests the handle through the composition root and stays there. Every group that changes the handle runs it (`cargo t-agent -E 'test(/runtime_tests::/)'`); compiling it with `--no-run` is not enough.
- **Invariant:** the sorted test names from `cargo nextest list` over all agent packages, with the binary id and module path prefix removed, equal the baseline after every phase, except for tests listed by name under the task that deletes or replaces them. The comparison is by name only. It shows a test that disappeared, not one that landed in the wrong package or lost an assertion, so each move task also runs the moved tests in their new package and states "no assertion change" where that is required.

### D13. Features, dependencies and special builds

- The kernel has no `remote`, `oauth`, `plugin-loaders` or `api` feature. It declares no `libp2p` dependency of its own and no source uses it (`cargo tree -p querymt-agent-runtime -e normal --depth 1` lists no `libp2p`); `libp2p` and `querymt-remote/kameo-mesh` are dependencies of `querymt-agent-mesh` only. Until task 10.8 the kernel still reaches `libp2p` transitively through `kameo/remote`, which `querymt-remote` and the workspace-hack enable, and its session actor matches `ActorStopReason::PeerDisconnected` (deviations.md DEV-57). Task 10.8 makes `kameo` used without `remote` in the kernel, or records with measured numbers why the workspace-hack keeps the path.
- `querymt-recipes`, and its `test-support` feature as a dev-dependency, move from the runtime's `Cargo.toml` to `querymt-agent-providers`. The kernel has no path to it.
- `querymt-agent` features select packages: `remote = ["dep:querymt-agent-mesh"]`, `oauth` forwards to `querymt-agent-providers/oauth`, `plugin-loaders` to `querymt-agent-providers/plugin-loaders` and `querymt/dynamic-plugins`, `api` gates the WebSocket server as today. `cfg(feature = "remote")` remains only in the composition root and in the bindings.
- No new external dependencies. Each new `Cargo.toml` takes the subset of `crates/agent-runtime/Cargo.toml` its code uses; versions used by more than one package move to `[workspace.dependencies]`. `cargo hakari generate` and `manage-deps` are rerun.
- `wasm32-wasip1` provider plugins: no agent package is in a provider's dependency closure; `cargo build -p qmt-openai --release --target wasm32-wasip1` is run once at the end as proof.
- `querymt-agent-py` and `querymt-mobile-ffi` use `querymt_agent::` paths; they are updated in the phase that changes a path they use and built in every phase.
- `querymt-gpui` (native and `wasm32-unknown-unknown`) depends on `querymt-agent-session-core` and `querymt-agent-protocol-types`, not on the runtime; typeshare output is compared byte for byte.
- `scripts/generate-types.sh` lists package directories by hand, and `crates/agent-runtime` holds 166 `#[typeshare]` items today. Every task that moves such an item to a new package adds that directory to the script in the same commit.

### D14. Method: seams in place, then renames

Same method as `split-agent-crate` D2 and `split-agent-runtime-crate` D2:
1. Introduce the seam inside `crates/agent-runtime` and move the feature behind it while it is still one crate.
2. Move the files with a commit that contains only `git mv`, so open branches rebase through renames. That commit does not build on its own; the commit after it, in the same PR, does. "Every phase passes" is therefore true of a PR and not of each commit, and a `git bisect` skips the rename commits, which each task names.
3. Add the `Cargo.toml`, the registration in the composition root, and CI and alias entries.

`querymt-agent-runtime` is renamed to `querymt-agent-kernel` when the last feature has left it.

```mermaid
flowchart TD
  P1[1 Baseline and boundary check] --> P2[2 Kernel extension API]
  P2 --> P3[3 Method router and capabilities]
  P3 --> T[3.9 to 3.13 Tracer: extract the scheduler,<br/>measure, review]
  T --> P4[4 SessionGateway in place]
  P4 --> P5[5 TurnPrincipal and SessionEndpoint<br/>no cfg remote in kernel files]
  P5 --> P6[6 Extract mesh]
  T --> P7[7 Stages, ports, KernelContext,<br/>AgentRuntime, session actor]
  P7 --> P8[8 Extract worktree, delegation, skills,<br/>dotagents, hooks, providers, middleware]
  P6 --> P9[9 Extract ACP, config, testkit;<br/>rename kernel; remove runtime]
  P8 --> P9
  P9 --> P10[10 Enforcement, measurement, docs, downstream]
```

Phase 2 lands the API of D2 as compiled, documented and tested code with no feature behind it. It is reviewed on its own, because every later phase is written against it.

**One package is extracted before the seams are built.** Until a package has its own `Cargo.toml`, nothing but a text scan checks the boundary (D15), and the contract of phase 2 has no user outside the crate. So the scheduler is extracted end to end straight after phase 3: its methods and notification through the router, its capability flag, its `start` and `stop`, its tests, its CI entries and a measurement. It is the smallest feature (3.6k lines) that uses all of those. It is not a clean leaf (Context), so the extraction brings three small pieces forward that are needed later anyway:

- the `OriginId` part of `TurnPrincipal` (D6), in place of the three `PeerTurn` uses and `owns_schedule`;
- the part of `EndpointResolver` that says whether a mesh is active and when that changes (D4, D9), in place of the scheduler's watch on the provider's mesh handle;
- `ScheduleControl`, a single port the scheduler provides and the mesh asks: pause, resume, trigger and remove a schedule for an origin, and, for the node manager's create and list, add a schedule, list them and say whether a scheduler is available (deviations.md DEV-21). It replaces the node manager's own scheduler slot, its lazy start of a scheduler (`get_or_start_scheduler`), which moves behind the port, and its `PeerScheduleMutation` code.

The tracer landed the scheduler's `start` and `stop` (task 3.11, deviations.md DEV-22 (2), user decision (a)): `Schedules::start` starts the scheduler actor when the storage has a schedule repository and the lease is free, `Schedules::stop` waits until it has stopped and released its lease and leaves the extension stopped (after it the `ScheduleControl` port answers at once, as D2's ports do after their provider stopped: `available` false, `list` empty, a call refused, and no scheduler is started), and the hand-written `request_shutdown` step of `LocalAgentHandle::shutdown` and `ScheduleControl::request_shutdown` are gone. The scheduler therefore stops before delegation and its delegates, as the spec says; `shutdown_stops_the_scheduler_before_delegation_and_its_delegates` asserts it in a root with both and the **BREAKING** `CHANGELOG.md` entry is in place.

Task 3.13 reports what the extraction cost, what the measurement shows and every place where the contract did not fit, and the change goes on after that report is reviewed. There is no numeric threshold.

Phases 4 to 6 (mesh) and 7 to 8 (the other features) are independent in design after the tracer and can run in parallel: `LocalSession` and per-session state come from phase 2, and worktree placement uses its own port, not the mesh's `SessionObserver`. They are not independent in files. Tasks 5.1 and 7.5 both edit `agent/execution/tool_calls.rs`, `agent/execution/turn.rs` and `agent/session_actor.rs`, and both streams lower values in the allowance file, so the stream that lands second rebases over the first. Within phase 8 the order is worktree, delegation, then the rest in any order, because of the edges in D1. For skills and dotagents (deviations.md DEV-79, user decision (B)): dotagents is extracted before skills and depends on the runtime's `skills` paths until the skills extraction (task 8.4) switches it to `querymt-agent-skills`; nothing moves below the kernel for this and D1 is unchanged. `add-model-recipes` group 15 has landed, so the model selection seam (task 7.12) waits for nothing.

### D15. Enforcement

`scripts/check-agent-kernel.py`, run in CI, fails when:
- the kernel's production lines (lines before a file's first `#[cfg(test)] mod`) exceed the budget in `scripts/agent-kernel-allowance.json`;
- a feature package's `Cargo.toml` has a dependency on another feature package that the allowance file does not list, or the kernel's has one on any feature package;
- the kernel's public items differ from the committed list `scripts/agent-kernel-public-api.txt`. The script writes the list from the sources (item path and kind), so a change to the kernel's surface is a visible diff in review.

The allowance file starts at the measured values and is only ever lowered. The budget ends at 25k lines, set in task 10.2. The starting values are those measured once the phase-2 API (task 2.6) is in the kernel, because that phase adds kernel code by design; from then on they are only lowered.

**While everything is one crate (phases 2 to 8), Cargo cannot see the boundary.** For those phases only, the script runs on the kernel file list of D1 inside `crates/agent-runtime` and also counts the words `mesh`, `peer`, `delegat`, `worktree`, `skill`, `schedul`, `dotagent`, `hook`, `recipe` outside comments, against a per-word allowance. This count is a progress meter and not the boundary: it cannot tell a seam from a renamed dependency, and it counts kernel names such as `HookCx`. It also cannot see a method call: `handle.scheduler()` in a kernel file names no feature module, and the handle has `impl` blocks in 28 files (Context). And the line budget can be met by moving types below the kernel, which D1 does five times, so a lower count is not by itself less coupling. So each task that lowers a count also lists the references it removed, the tracer extraction (D14) tests the boundary with the compiler before the large seams are built, and the count is dropped in task 10.2, when the Cargo edges enforce the boundary.

**References between packages are found from resolved references, not from text** (user steering of 2026-12-17, task 11.1, deviations.md DEV-58). `scripts/arch-boundary.py` reads rust-analyzer SCIP indexes of the runtime, the mesh, the scheduler and later packages, maps each file to its D1 package (`PACKAGE_RULES`, packages not extracted yet included) and prints every reference from package X to package Y that has no D1 edge; `--expect-zero 'X->*'` fails on one. The regex reference scan of `check-agent-kernel.py` is not extended any more; that script keeps the line budget, the package edges and the public-item list.

No item is made `pub` only to cross a package boundary without a decision: the packages are built with `unreachable_pub`, and there is no `#[doc(hidden)] pub` allowance.

### D16. Measurement

`scripts/measure-agent-edit-loop.sh`, two runs each, same machine, with date and `rustc -V`, recorded in tasks.md:
- before (phase 1): the table of `split-agent-runtime-crate` task 1.1 is reused if `rustc -V` is unchanged, otherwise rerun;
- after the tracer (task 3.12): a shift probe in the kernel and in the scheduler package, with `t-scheduler --no-run`, `cl-scheduler`, `t-runtime --no-run` and `cl-runtime`;
- after phases 6, 8 and 10: a shift probe in one file each of the kernel, the mesh, delegation and ACP, with that package's `t-<pkg> --no-run` and `cl-<pkg>`, and the root's `cargo t-agent --no-run`; wall time, peak RSS, largest process;
- first build of `cargo t-agent --no-run` in a fresh worktree.

Phase 6 (task 6.8, 2026-12-17, `rustc 1.100.1`): a shift probe in `agent/session_actor.rs` gives `t-runtime --no-run` 18.1 / 18.6 s (1.1: 21.4 / 21.0 s), `cl-runtime` 8.7 s (10.1 s) and `t-agent --no-run` 18.7 / 18.1 s (31.3 s); a probe in the mesh's `node_manager.rs` gives `t-mesh --no-run` 11.5 s, `cl-mesh` 3.8 s and a runtime that is not rebuilt (`t-runtime --no-run` 1.4 s, `cl-runtime` 0.8 s). The full table is in tasks.md 6.8.

## Risks / Trade-offs

- [The gateway changes the remote identity of every session in one commit] → It is done in place in phase 4, behind the existing mesh tests, before any file moves. The eight tests that pin subscription behaviour (four in `agent/session_actor.rs`, two in `agent/remote/tests.rs`, two in `agent/handle/remote_connect.rs`) move to the gateway and keep their assertions.
- [A route closure that calls the session directly could reorder two requests from one peer that today queue in one mailbox] → Calls that go to the actor still queue in its mailbox in arrival order; only subscription state and plain reads leave it. Task 4.7 adds an ordering test for prompt, steer and cancel from one peer.
- [Trait objects on the turn path (principal, stage handlers, `Tool::after_call`, session tools) and a `TypeId` lookup per raised stage] → All are per turn, per stage or per tool call, none per token. `crates/agent/benches/turn_step.rs` is run before phase 2 and after phases 5 and 7.
- [A port nobody provides is `None` at run time, not a compile error] → That is the state of a build without the feature. An extension that needs a port declares it, and the runtime is not built without it (D2). The capabilities golden test and `listed_method_is_served` catch a predicate that reads the wrong port.
- [Fifteen stage types replace fifteen hook calls] → Each stage is one commit that swaps one call, and the hooks tests pass after each. The stage and outcome types take their fields from today's request and result types unchanged.
- [The relative order of a hook and repository knowledge delivery changes at a stage] → Task 7.3 records today's order at each of the three stages delivery shares with a hook before it moves delivery. Hooks are decide handlers and delivery is an enrich handler, so delivery runs second and not at all after a block (D2).
- [The stop order changes] → The scheduler now stops before delegation, so no schedule fires into a runtime whose delegates are stopping. The mesh still stops after delegation. The spec names the order, `shutdown_order` asserts it, and `CHANGELOG.md` records it.
- [The start order changes: the mesh is joined before the delegation listener starts] → The listener needs no mesh to start, and a member gets the mesh through its `MemberInstaller` whenever it is built. Task 7.9 runs the delegation and mesh tests against the computed order and records any test that depended on the old one.
- [Shutdown can take longer: it waits for every feature, up to a deadline each and a cap in total] → Today only delegation and its members are awaited. Task 2.3 records today's shutdown time as the reference, and the two numbers are configuration of the builder (D2).
- [`install` and `install_member` drift apart, and a member silently loses a feature] → `member_gets_what_its_parent_provides` compares a member with its parent and fails on a difference that is not listed (D3).
- [A session-scoped handler resolves the owner itself, so a handler that forgets to ask `SessionHost` serves the session from the connection's runtime] → This is how every handler works today, and the handle tests of a profile-bound and a delegate session (task 3.1) assert the owner's answer. Handing the call to the owner's router was rejected because each of today's handlers reads state of the connection's runtime and its answers would change (D4, deviations.md DEV-12).
- [`Tool` gets two methods, so every implementor in every package rebuilds once] → Both have defaults, so no implementor changes. The trait is in a file of its own for this reason (`querymt-agent-services` `tools/tool.rs`).
- [The tracer shows that the contract does not fit] → That is its purpose. It runs before the gateway and the turn-loop seams, when changing the contract costs one feature and not ten (D14, task 3.13).
- [The kernel budget is missed because MCP, compaction and elicitation are large] → Today the MCP files (`agent/{mcp,mcp_server_change,mcp_server_set,session_mcp}.rs`) are 1.9k lines with tests, compaction (`session/compaction.rs`, `agent/execution/maintenance.rs`) is 1.8k production lines and `elicitation.rs` 1.6k. If the kernel ends above 25k, task 10.2 records the measured size and the three largest files, and the budget is set there; extracting them is a follow-up, not part of this change.
- [Feature packages still rebuild when the kernel's public surface changes] → Inherent to a star. The kernel's surface is kept to the traits and handles in D2 to D9, and the committed public-item list (D15) shows every change to it. Phase 10 reports how often the kernel was edited during phases 6 to 9.
- [The tool list or the cache prefix changes when session tools are bound through a list port] → The order is contribution order, fixed in the root and independent of the lifecycle order (D2); the existing prompt and cache-prefix tests (`agent/execution/prefix.rs`, `agent/prompt_usage_tests.rs`) are the guard.
- [Capabilities list changes break a client that treats an unknown method as an error] → The additions are methods that were already served. `querymt-gpui` and `qmacp` manifests are checked in task 10.6.
- [Merge conflicts with eleven open changes] → In-place seam commits are small; move commits are renames only.
- [`add-model-recipes` has one task open, in its group 19] → It is an integration check and rebases like the other open changes. Its group 15 has landed, so task 7.12 records what that group added to the files the selection seam cuts.
- [The selection seam changes which check runs first when a model is picked] → The port is asked once, before the current-binding shortcut, and is told whether the shortcut applies, which is the one fact the second place depends on today (D6). The 13 tests of `select_tests` and the 3 of `cached_tests` in `session/recipes.rs` pass without an assertion change.
- [Log filters on module paths change] → `agent/remote/mod.rs` `log_target_tests` is copied to each package and asserts its prefix; docs and `CHANGELOG.md` list the new prefixes.
- [Items become `pub` only because they cross a package boundary] → `unreachable_pub` and the committed public-item list of the kernel (D15) make each one a reviewed decision; task 10.3 checks that each is documented.
- [Twelve new packages add `Cargo.toml`, CI and alias upkeep] → One table in `scripts/ci-agent-affected.sh` drives path filters, clippy and coverage flags; aliases follow one pattern.

## Migration Plan

Nothing to deploy and no data to migrate: no session DB, configuration or typeshare change.

- **Mesh:** nodes must run builds from the same side of phase 4. That phase also renames a variant of the wire error (D8 G2). A mixed pair reports an incompatible build. `CHANGELOG.md` says so under "Unreleased", and the phase lands in one release.
- **Rust users of `querymt_agent`:** paths change in the phases that move code; the workspace's own users (`querymt-cli`, `querymt-agent-py`, `querymt-mobile-ffi`, examples, benches) are updated in the same commit. The closure of `AgentBuilder::middleware` takes the factory context instead of the handle (D3).
- **Shutdown:** the scheduler stops before delegation, and shutdown waits for each feature up to its deadline (D2). `CHANGELOG.md` says so under "Unreleased".
- **Rollback:** each phase is one PR or a short series and can be reverted on its own; a rename commit reverts cleanly. Reverting phase 4 restores the old message ids and therefore mesh compatibility with older builds.

## Open Questions

- **Does delegation to a peer need more than `EndpointResolver` and the two routing tools?** `delegation/` names `agent::remote` 30 times, tests included. Task 8.3 lists the production sites before the delegation move; if one needs a new port, it is added to D6 and the task list gains one seam task. The package boundary does not change. *Answered by task 6.1's review (deviations.md DEV-52):* the mesh move itself needs the seam, because `delegation/` (40 production gates), the routing tools and the in-place mesh composition name the mesh and the runtime may not depend on the mesh package. By the user's decision (c) the seam is two tasks, not one, both before the move: 6.2 (delegation's peer paths through ports and the routing tools as a mesh contribution) and 6.3 (the composition and the other non-kernel references). Their new ports are added to D2 and D6 in their own commits; 8.3 then confirms that no delegation site is left.
- **Does a pinned artifact that becomes a provider need more than `Extension::start`?** `add-model-recipes` group 15 has landed: trusted pins are registered with `PluginRegistry` at start-up and on `querymt/refreshModels`, and none under a profile with locked providers. The composition root knows the profile's provider mode (`AgentBuilder::with_profile_provider_check`). Task 7.12 records what group 15 added and whether the providers extension must be given that mode when it is composed.
- **Where does `session/load_snapshot.rs` end up?** It calls two projection functions of `acp/shared.rs` (Context). Task 9.2 lists its callers and decides by this rule: if a kernel file calls it, the two functions move into the kernel next to it, since they are pure and name only protocol types; otherwise the file moves to `querymt-agent-acp`.
- **Does repository knowledge delivery fit the stages as they are?** `attach_policy` does not: it has the stage `SessionPrepared` (D6). `orientation_contexts` runs after the prompt hook and before the user's prompt is stored. If something between the two moments matters to it, task 7.3 adds a stage for it; the approach does not change. The same task checks that `index_contexts` and `post_compaction_contexts` read nothing that `StageCx` and the stage's fields do not give.
- **Does `SessionHost` cover every use of the profile host in kernel-list files?** There are about twenty (Context). Task 7.9 lists each one and decides by this rule: a question about who owns a session goes through the port; anything else moves, with the function that asks it, to the profiles or the worktree extension. A use that fits neither is recorded and gets a method on the port, which is a kernel edit shown in the public-item list. *Answer (task 7.9, deviations.md DEV-119):* no. The uses that are not a question of who owns a session are the methods of the new single port `ProfileHost` (D3), not methods of `SessionHost`; `SessionHost` keeps `resolve`, `resolve_loaded`, `adopt`, `forget` and the binding read. The kernel files do not move these functions: they stay, and every call is listed in task 7.9.
- **Does any session-scoped method have to run on the connection's runtime?** Answered by task 3.1: all eight do, so every call is served by the connection's runtime and a handler finds the owner through `SessionHost` (D4, deviations.md DEV-12).
- **Are a 5 s deadline and a 15 s cap right?** Both are choices. Task 2.3 records how long shutdown takes today, and the numbers are set from that.
- **Does the contract hold for a real feature?** Task 3.13 reports on the scheduler extraction, and the change goes on after review. There is no numeric threshold.
- **Final kernel budget.** Set from the measurement in task 10.2.
- **The `/worktree` subcommand list and help text.** The `/worktree` subcommand list (`WORKTREE_SUBCOMMANDS`) and its help text are still in `querymt-agent-core` (D1, user decision (D) on DEV-65), so a change to them rebuilds every package. Recorded, not addressed by this change. (Settled by deviations.md DEV-83, user decision "PROMPT SEAM": the earlier item "extensions registering their own built-in commands is not designed here" is replaced by the built-in command handler of D6, one handler per `Builtin`, designed and built only when task 8.1 is redone after 7.9; it answers the prompt, it does not move the list or the help text.)
- **The MCP skill eligibility and description rules are kernel code.** `server_name_is_eligible`, `filter_listed_skills`, `sanitize_description` and the discovery around them moved from skills to the kernel's MCP code (D1 skills row, D6, deviations.md DEV-80, user decision (C)), so an edit of them now rebuilds every package. Recorded, not addressed by this change.
- **A non-built-in tool that shares a built-in's name gets the built-in's `after_call`** (deviations.md DEV-85, user decision (A); D6, "Known limit"). It can occur today under `ToolPolicy::ProviderOnly`, where an MCP or provider tool named `write_file` or `delegate` runs while the lookup finds the built-in. Recorded, not addressed by this change; a fix would look `after_call` up by the call's target (`ToolTarget::Builtin`) instead of its name.
- **Under `all`, a delegate that finished before a steer is never reported to the parent model** (deviations.md DEV-90, user decision (A); D6, "Cancel-safety and its exception"). A known defect, kept by this change for behaviour parity. The fix is DEV-90 option (B): when a steer parks the set, report the outcomes `all` collected at the next reconcile, one by one, like any outcome of a parked delegation; `steer_drops_what_an_all_wait_collected` then changes on purpose. Not part of this change; also on the follow-up list of `tasks.md` ("Workflow follow-up").
- **Do members run hooks?** Not in production, as before this change (user decision on deviations.md DEV-77 item 2; recorded, no code now). Production delegates are composed without the hooks extension: `build_local_member` installs only `MemberContext::member_extension_factories()`, and the one production list, `querymt_agent::member_extensions()` (passed by `AgentBuilder::build`), lists the mesh's extensions only (`None` without the `remote` feature). Since the mesh part of task 7.9 (DEV-102) that list is gone: a member gets what the `MemberInstaller`s on its root's port add (the in-place skills, middleware, worktree and knowledge installers and, with the `remote` feature, the mesh's), and no production installer adds the hooks extension, so this still holds. Before 8.2 a member built its own `AgentConfigBuilder` with `Hooks::disabled()`, so no member ran hooks then either. `MemberBuildSpec::hooks` has no production reader: it is declared and set to `HooksConfig::default()` in `MemberBuildSpec::new`, and nothing reads or assigns it. A config file cannot set it: `DelegateConfig` (`[[delegates]]`) has no `hooks` field and is `deny_unknown_fields`, so a `hooks` key on a delegate fails to parse; `MemberBuildSpec::from_delegate_config` and `from_protocol_plan` (`.agents` profiles) do not set it, `DelegateConfigBuilder` has no hooks setter, and `[agent.hooks]` reaches only the root (`builder_from_config*` -> `AgentBuilder::hooks_config`). Only Rust code could write the `pub` (doc-hidden) field, and nothing would read it. Whether members get hooks (the root's, their own, or none) and whether the field goes is for a later change; when they do, the composition root adds the hooks factory to the members' list.
- **A delegation left `Running` by a previous process stays `Running`** (deviations.md DEV-99 point 4; follow-up, no code now). A delegation can be left `Running` when the process ends before the delegation extension's stop has recorded it (a stop that overran its deadline at process exit, see D2 "Stopping", or a crash or kill, which was always possible). Nothing in the code looks at such a row on start: the only non-test readers of delegation rows are the history view (`agent-sqlite` `view_store.rs`, which shows the stored status) and the retry count of `create_delegation` (`agent-services` `session/runtime.rs`, which counts `Failed` rows); `claim_delegation` answers `AlreadyClaimed` for a `Running` row and the orchestrator ignores that answer; the listener subscribes to the live fanout only, so no `DelegationRequested` is replayed; and `start` of the delegation extension scans nothing. The row stays `Running` with no `completed_at`, and the files of an isolated delegation stay retained. A resumed parent session does not wait for such a row either (examined in the review of DEV-99): a wait lives only in the in-memory `Turn` (`turn.waits`, `agent/execution/wait.rs`) and is opened only from the `WaitTicket` that the parent's own `delegate` call returns in that turn (`builtin_tools/delegate.rs`), so the turn that waited ends with the process and nothing reopens its wait; on load, `session/run_reconcile.rs` `reconcile_orphaned_run` closes the parent's unfinished run as `interrupted` (and its open tool calls) but looks at no delegation. The delegation's waiter (`delegation/wait.rs`) reads only journal terminal events (`load_delegation_terminals`: `DelegationCompleted`, `DelegationFailed`, `DelegationCancelled`), never the row status, so even a wait that a later code path opened for such an id would find no terminal event and, with no timer of its own, wait until a steer or the run's cancellation. The parent model is therefore never told the delegation ended. The question is whether `Extension::start` of delegation should settle `Running` rows of its store (to `Cancelled` or `Failed`, with the settle step for the child) or whether the status stays as the record of an interrupted run.
