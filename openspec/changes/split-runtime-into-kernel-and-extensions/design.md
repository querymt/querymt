# Design

## Context

See proposal.md (Why). This section records the measured state the decisions rest on. Line counts are `wc -l` on the working tree of `feat/gpui_mesh` on 2026-12-08, comments and blanks included, tests included unless stated. That branch does not hold the recipe code of `add-model-recipes` groups 1 to 12 (`d87e8d2d1..1db986082`): 3.0k lines in `crates/agent-runtime/src`, 1.6k of them tests, in three new files. Those lines were added to the totals, the `agent/handle/`, `session/` and `agent/*.rs` rows, the test split and the method counts below on 2026-12-09, from `1db986082`.

**Size by area** (`crates/agent-runtime/src`, 246k lines, 294 files):

| Area | Lines | Area | Lines |
|---|---|---|---|
| `agent/execution/` | 26.5k | `skills/` | 7.7k |
| `agent/handle/` | 24.1k | `config/` | 6.5k |
| `agent/remote/` | 22.3k | `hooks/` | 5.8k |
| `acp/` | 21.3k | `control/` | 5.8k |
| `agent/*.rs` (session actor, materializer, registry, cross-feature tests) | 48.5k | `test_utils/` | 5.0k |
| `delegation/` | 13.3k | `api/` | 4.2k |
| `dotagents/` | 12.4k | `auth/` | 4.1k |
| `session/` | 11.5k | `scheduler/` | 3.6k |
| `middleware/` | 8.4k | `slash_commands/` | 2.9k |

About 130k lines are tests: 50.6k in dedicated test files and 79.1k in inline `#[cfg(test)] mod` tails.

**Where the features meet.** Five places hold every feature at once:

- `agent/handle/mod.rs` `LocalAgentHandle`: 28 files contain an `impl LocalAgentHandle` block, with about 300 methods. Its fields cover mesh (11 of them behind `cfg(feature = "remote")`), OAuth, profiles, the scheduler, delegation, recipe downloads and the slash watcher. The name appears 112 times in `agent/handle`, 59 in `delegation`, 42 in `acp`, 35 in `control` and 21 in `elicitation.rs`.
- `agent/agent_config.rs` `AgentConfig`: 42 fields, among them `roster`, `skill_catalog`, `schedule_repository`, `knowledge_store`, `workspace_service`, `hooks`, `slash_command_registry`, `todo_store`, `pending_elicitations`. `middleware/factory.rs` `MiddlewareFactory::create` takes the whole struct.
- `agent/handle/ext.rs` `ext_method_handler`: one `match` over 71 literal method names plus two constant groups. `control/capabilities.rs` `get_capabilities` keeps a second, hand-written list of methods and notifications; 11 served methods are in the first and not the second.
- `agent/session_actor.rs` `SessionActor`: 57 `Message` impls and 89 `cfg(feature = "remote")` sites.
- `acp/shared.rs`: 4.8k production lines, of which `AcpLiveEventTranslator` and the replay functions translate every event kind of every feature.

**The mesh is not a module.** 847 `cfg(feature = "remote")` sites in 61 files. Outside `agent/remote/` the largest are `agent/session_actor.rs` (89), `session/provider.rs` (65), `agent/session_registry.rs` (59), `agent/handle/session_operation.rs` (43), `model_inventory.rs` (42), `scheduler/mod.rs` (37) and `api/sessions.rs` (33). `middleware/middleware_driver.rs` `Middleware` has a `cfg(feature = "remote")` method (`fallback_context_tokens`) and `supports_restricted_mesh`.

**Feature-to-feature references** (`crate::` path counts, tests included): `delegation` names `worktree` 54 times, `agent::remote` 30, `dotagents` 14, `hooks` 9; `dotagents` names `delegation` 7 and `skills` 6; `hooks` names `worktree` 9; `auth` names `model_inventory` 2. `scheduler`, `slash_commands` and `skills` name almost only kernel-side modules.

**Recipes sit in kernel files.** `add-model-recipes` had no feature package to use:

- `agent/session_actor.rs`: `apply_recipe_selection` and two branches of `apply_model_selection`, which call `querymt_recipes::document::parse_model_selector` and `RecipeService::default_recipe_for`.
- `session/provider.rs` `SessionProvider`: a `recipes` slot with `set_recipes`, `recipes()` and `recipe_provider_name`. `agent/agent_config_builder.rs` fills it from `RecipeService::from_environment`.
- `session/recipes.rs` (1.2k lines): `RecipeService`, `SelectError` and `reported_model_id`, which `agent/handle/core.rs` and `agent/session_actor.rs` call for the model id a session reports.
- `agent/handle/mod.rs`: the field `recipe_downloads`. `error.rs`: `AgentError::RecipeRejected`.
- `agent/handle/ext_recipes.rs` (six `querymt/recipes/*` methods) and `agent/recipe_downloads.rs` (the download task and the `querymt/recipes/downloadProgress` notification).

The model list and recipes call each other. `model_registry.rs` `add_recipes` asks the recipe service for entries and marks cached files with their default recipe; `agent/handle/ext_models.rs` reloads recipes and refreshes catalogs; a finished download and a changed catalog call `model_inventory.rs` `ModelInventory::invalidate_local`. `querymt-recipes` (`crates/recipes`, 3.8k lines) is a lower package with no agent dependency.

**What already works as a plug-in point:** `querymt_agent_services` `Tool`, `middleware/middleware_driver.rs` `Middleware` with `middleware/factory.rs` `MiddlewareFactory`, `profile_host.rs` `ProfileRuntimeHost`, `agent/session_mcp.rs` `SessionMcpAttachmentSource`, `agent/remote/transport.rs` `MeshTransport`.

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
- Adding a feature needs no edit in the kernel beyond, at most, a new contribution point.
- Each phase lands on its own with all tests passing and recorded measurements.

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
  delegation --> worktree
  dotagents --> delegation
  dotagents --> skills
  root --> ext
  ext -. dev .-> testkit
```

| Package | Directory | Contents today (under `crates/agent-runtime/src`) | Lines today |
|---|---|---|---|
| `querymt-agent-config` | `crates/agent-config` | `config/`, `template.rs` | 9.4k |
| `querymt-agent-kernel` | `crates/agent-kernel` | `agent/execution/`, `agent/{session_actor,session_registry,session_materializer,messages,core,agent_config,agent_config_builder,turn_control,tools,utils,objective,event_chunk,mcp,mcp_server_set,mcp_server_change,session_mcp,session_tool_inventory,load_telemetry,protocol}.rs`, `agent/builtin_tools/` (except `delegate.rs`, `route_delegation_to_peer.rs`, `use_remote_provider.rs`), `session/` (except `recipes.rs`), `middleware/{middleware_driver,driver,factory,state,assembly,error,flow}`, `elicitation.rs`, `error.rs`, `send_agent.rs`, `chat_session.rs`, the kernel half of `agent/handle/` (D3) | about 75k with tests before the cuts; target 25k production |
| `querymt-agent-testkit` | `crates/agent-testkit` | `test_utils/` | 5.0k |
| `querymt-agent-mesh` | `crates/agent-mesh` | `agent/remote/`, `agent/handle/{remote_connect,remote_mesh,remote_nodes,remote_sessions,ext_mesh,ext_remote}.rs`, `control/{mesh,remote}.rs`, `api/mesh/`, the mesh halves of `agent/session_registry.rs`, `model_inventory.rs`, `scheduler/mod.rs`, `session/provider.rs`, the two routing tools | about 35k |
| `querymt-agent-worktree` | `crates/agent-worktree` | `agent/handle/ext_worktree_ops.rs`, `agent/{undo,snapshots}.rs`, `agent/undo_tests.rs`, `agent/undo_integration_tests.rs`, the worktree half of `agent/session_materializer.rs` | about 8k |
| `querymt-agent-delegation` | `crates/agent-delegation` | `delegation/`, `agent/builtin_tools/delegate.rs`, `agent/handle/{delegation_hold,roster_changes,ext_roster}.rs`, `control/delegate_models.rs`, `agent/delegation_loop_tests.rs`, the delegation half of `agent/execution/wait.rs` | about 19k |
| `querymt-agent-skills` | `crates/agent-skills` | `skills/`, `slash_commands/`, `agent/slash_reload.rs` | 10.9k |
| `querymt-agent-dotagents` | `crates/agent-dotagents` | `dotagents/` | 12.4k |
| `querymt-agent-hooks` | `crates/agent-hooks` | `hooks/` | 5.8k |
| `querymt-agent-scheduler` | `crates/agent-scheduler` | `scheduler/`, `control/schedules.rs`, `agent/handle/{scheduler,ext_schedules}.rs` | 4.4k |
| `querymt-agent-providers` | `crates/agent-providers` | `auth/`, `mcp_auth.rs`, `model_inventory.rs`, `model_registry.rs`, `agent/handle/{ext_auth,ext_models,model_registry}.rs`, and the recipe files `session/recipes.rs`, `agent/recipe_downloads.rs`, `agent/handle/ext_recipes.rs` | about 11.9k |
| `querymt-agent-middleware` | `crates/agent-middleware` | `middleware/{output_limit,dedup_check,parallel_edit_guard,context,modes,limits,presets}.rs` and their tests | about 6k |
| `querymt-agent-acp` | `crates/agent-acp` | `acp/`, `control/{notifications,elicitation_recovery,tool_inventory,capabilities}.rs` | about 24k |
| `querymt-agent` (existing) | `crates/agent` | gains `api/` (except `api/mesh/`), `profile_host.rs`, `agent/handle/{ext_profiles,ext_plugins}.rs`, `plugin_update.rs`, `knowledge/`, `agent/repository_delivery.rs`, cross-feature tests | about 9k added |

Rules:
- **A feature package depends on the kernel and on the lower packages. A feature-to-feature dependency is allowed only where the diagram shows it**: delegation uses worktree isolation, dotagents turns agent files into roster members and skills. A new edge is a design change.
- **The mesh depends on no other feature, and no other feature depends on the mesh.** Delegation to a peer, peer schedules and remote models reach the mesh through kernel traits (D6, D9).
- **`querymt-agent-acp` depends on no feature.** It gets methods, notifications and event projections from the registry (D4, D11).
- **Recipes live in `querymt-agent-providers`, and only that package depends on `querymt-recipes`.** The kernel has no path to `querymt-recipes`; recipe selection reaches a session through `ModelSelectionResolver` (D6).
- **MCP connections and compaction stay in the kernel** (proposal, Non-goals).

**Why a star:** `split-agent-runtime-crate` D1 states that in its chain "no pair of the four is independent, so nothing here compiles in parallel from scratch", and it keeps handle, delegation, mesh, ACP and control in one top package. The references between features counted above are few and one-directional once the handle and `AgentConfig` no longer carry them, so siblings are reachable.

**Alternatives considered:**
- *The four-package chain.* Rejected: it shrinks the compile unit and keeps the structure that makes the code hard to change.
- *Dynamic libraries or wasm components per feature.* Rejected: extensions exchange actor references, `Arc<dyn …>` and futures on one tokio runtime. An ABI over that is larger than the code it would separate.
- *One feature package for everything outside the kernel.* Rejected: it reproduces today's crate one level up.
- *A package of its own for recipes, `querymt-agent-recipes`.* Rejected: the model list and recipes call each other (Context), so it needs an edge to the providers package and a second seam back for marking cached files. `add-model-recipes` groups 14 and 15 add more calls in both directions (recipes listed per provider type, pinned artifacts registered as providers).

### D2. The extension contract

The kernel defines one trait and one registry. An extension is a value built by the composition root from its configuration section; it registers contributions once, before any session exists.

```rust
pub trait Extension: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn register(self: Arc<Self>, reg: &mut Registry) -> Result<(), ExtensionError>;
    async fn start(&self, rt: &Runtime) -> Result<(), ExtensionError> { Ok(()) }
    async fn stop(&self) {}
    fn report(&self, _caps: &mut CapabilitiesInfo) {}
}
```

Contribution points on `Registry`. Each replaces a place where features are hard-wired today:

| Contribution | Replaces |
|---|---|
| `method(name, available, handler)`, `notification(name, available)` | `agent/handle/ext.rs` `ext_method_handler`, the lists in `control/capabilities.rs` `get_capabilities`, the constants `QMT_NOTIFICATION_*` in `acp/shared.rs` and `DOWNLOAD_PROGRESS_METHOD` in `agent/recipe_downloads.rs` |
| `tool(Arc<dyn Tool>)`, `tool_source(...)` | the built-in tool list in `agent/builtin_tools/`, tools added by `agent/agent_config_builder.rs` |
| `middleware_factory(Arc<dyn MiddlewareFactory>)` | the fixed registration in `middleware/factory.rs` |
| `interceptor(Arc<dyn LifecycleInterceptor>)` | direct calls into `hooks/engine.rs` from `agent/execution/` and `agent/session_actor.rs` |
| `session_observer(Arc<dyn SessionObserver>)` | mesh export in `agent/session_registry.rs` `SessionRegistry::register_prepared_session`, slash reload, worktree binding in `agent/session_materializer.rs` |
| `endpoint_resolver(Arc<dyn EndpointResolver>)` | `agent/remote/actor_ref.rs` `SessionActorRef::Remote` and the remote arms of `agent/handle/session_operation.rs` |
| `provider_source(...)`, `model_source(...)` | `session/provider.rs` use of `agent/remote/provider_host_backend.rs` `hosted_provider`, the `cfg(feature = "remote")` function in `model_inventory.rs` |
| `model_selection(Arc<dyn ModelSelectionResolver>)` | the recipe branches of `agent/session_actor.rs` `apply_model_selection`, `SessionActor::apply_recipe_selection`, the `recipes` slot of `session/provider.rs` `SessionProvider`, the `recipe:` test in `session/recipes.rs` `reported_model_id` |
| `prompt_contributor(...)` | skill, roster and repository-knowledge text assembled in `agent/execution/` and `agent/agent_config.rs` |
| `wait_source(...)` | delegation completion handling in `agent/execution/wait.rs` `DelegationRecovery` |
| `event_projector(kinds, projector)` | the per-kind arms of `acp/shared.rs` `AcpLiveEventTranslator` |

`start` and `stop` follow the order in specs/agent-extensions ("Features start in order and stop in reverse", "An aborted startup stops what it started"). They replace the hand-written `LocalAgentHandle::shutdown` and the fields `delegation_service`, `scheduler_handle`, `slash_global_watch`, `mesh` in `agent/handle/mod.rs`.

Extension state lives in the extension value. Code inside the extension's package reaches it directly. Another package reaches it with `rt.extension::<T>()` only when it has a Cargo dependency on that package (D1); the lookup returns `None` when the extension is not composed.

**Alternatives considered:**
- *Global registration with `inventory` or `linkme`.* Rejected: the composition root should state what a build contains, in order, and tests must be able to compose a subset.
- *One trait per contribution point, no common `Extension`.* Rejected: start/stop order and the capabilities report need one list.

### D3. `Runtime` replaces `LocalAgentHandle`

The kernel's `Runtime` holds what every agent needs: the kernel context (D5), the session registry and materializer, the client bridge state, default mode and reasoning effort, and the composed extensions. The methods in `agent/handle/{core,session_control,session_lifecycle,session_config,session_operation,send_agent_impl,send_agent_lifecycle,send_agent_config,agent_handle_impl,admin_cancel,runtime_observation}.rs` stay on it. Every other `impl LocalAgentHandle` file moves to the package named in D1 and becomes methods on that extension taking `&Runtime`.

`send_agent.rs` `SendAgent` stays the ACP-facing trait and is implemented by `Runtime`. Extension methods are dispatched by the registry router, not by `SendAgent::ext_method` matching names.

There is no trait over the whole handle. Where a feature needs something from another, it is one of the contribution points in D2.

### D4. Method routing and the capabilities report

`Registry::method` stores a boxed handler per method. `ext_method_handler`'s doc comment explains why each handler future is built in its own function (a single `match` made one 673 KiB frame); the router keeps that property because each registration is its own function.

`available` is a predicate over the extension's current state. `querymt/capabilities` lists a method when it is registered and available, and a call to a registered method always reaches its handler, so a method of a present but inactive feature keeps its present answer (specs/agent-extensions, "A method of an absent feature is not found"). An unregistered name is answered by the router with `-32601`.

`control/capabilities.rs` `CapabilitiesInfo`, `ControlFeatureInfo`, `ControlTransportInfo` and `ControlAgentInfo` move to the kernel unchanged, with their `#[typeshare]` attributes. The kernel fills `methods` and `notifications` from the registry and the kernel-owned flags; each extension sets its own flags in `Extension::report`. A new feature flag is still an edit of this struct, because the struct is a typeshare contract with `querymt-gpui`.

A golden test records the report for the builds and states listed in task 2.5 and fails on any difference other than those the spec names.

### D5. `KernelContext` replaces `AgentConfig`

`AgentConfig` keeps the fields the turn loop reads on every turn and loses the rest:

| Stays (kernel) | Moves to |
|---|---|
| `provider`, `storage`, `event_sink`, `tool_config`, `tool_registry`, `middleware_drivers`, `auth_methods`, `mcp_servers`, `shared_oauth_servers`, `max_steps`, `permissions`, `max_prompt_bytes`, `execution_timeout_secs`, `execution_policy`, `compaction`, `pending_elicitations`, `session_mcp_attachment_source`, `session_bridges`, `default_mode`, `default_reasoning_effort`, `workspace_manager_actor`, `context_window_override`, `stored_shape_check`, `todo_store` | |
| | delegation: `roster`, `delegate_model_overrides`, `delegation_wait_policy` |
| | worktree: `workspace_service`, `snapshot_policy`, `snapshot_backend`, `snapshot_gc_config` |
| | skills: `skill_catalog`, `slash_command_registry`, `slash_commands_config` |
| | hooks: `hooks` |
| | scheduler: `schedule_repository` |
| | root (knowledge delivery): `knowledge_store`, `repository_knowledge`, `repository_delivery`, `repository_retrieval_usable`, `counted_in_retrieval_usable` |
| | removed: `owner_host` (the owner is the `Runtime`) |

`MiddlewareFactory::create` takes a `FactoryContext` with the kernel context and `&Registry` lookups instead of `&AgentConfig`. `Middleware::fallback_context_tokens` and `supports_restricted_mesh` become one un-gated method `restricted_turn_support()` read through the turn principal (D6).

`provider` (`session/provider.rs` `SessionProvider`) stays without its `recipes` slot, `set_recipes`, `recipes()` and `recipe_provider_name`. The recipe service and the handle's `recipe_downloads` become state of the providers extension, which builds the service where `agent/agent_config_builder.rs` calls `RecipeService::from_environment` today. Tests that call `set_recipes` replace the service on the extension value. `SessionProvider::is_profile_model` stays: it names no feature.

The struct is renamed `KernelContext` when the last feature field leaves, so the rename is one mechanical commit.

### D6. Seams in the turn loop

Five traits in the kernel let features take part in a turn, or in the choice of its model, without the kernel naming them.

**`TurnPrincipal`** — who asked for this turn. `agent/session_actor.rs` `TurnAuthority` becomes `{ Local, External(Arc<dyn TurnPrincipal>) }`; `PeerTurn` moves to the mesh package almost unchanged and implements it.

| Method | Replaces |
|---|---|
| `check(binding)`, `check_mutation()` | `PeerTurn::grant_for`, `PeerTurn::check_mutation`, the peer branch of `agent/execution/turn.rs` `TurnEnv::require_turn_authority` |
| `revoked(binding)` (a future that ends the turn) | `PeerTurn::revoked` |
| `same_origin(other)`, `origin_label()` | `TurnAuthority::can_control`, `owns_schedule`, the `"peer"` label in `delegation/core.rs` |
| `tool_policy()` (restricted, shell, confined read) | `TurnEnv::allows_workflow_tool`, `restricted_mesh_turn` |
| `provider_route(session)` | `session/provider.rs` `SessionHandle::for_mesh_turn`, `routes_to_peer_node` |
| `interaction_scope()` | `agent/session_actor.rs` `PeerInteractionScope` |

**`LifecycleInterceptor`** — the stages `hooks/config.rs` `HookEventConfig` names (session start and end, prompt submit, pre and post tool use, permission request, context, stop, pre and post compaction), with the decisions hooks can return today. Delegation and roster stages are raised by the delegation package through the same interceptor list, as named custom stages. The hooks package registers one interceptor; hook behaviour is unchanged.

**`WaitSource`** — something outside the session that a turn can suspend on. The generic half of `agent/execution/wait.rs` (`WaitCondition`, suspend, resume, `inject_wait_message`) stays; `DelegationRecovery`, `recovery_outcomes` and the delegation outcome formatting move to the delegation package behind the trait.

**`PromptContributor`** — text and cache-prefix parts added to the system prompt and context. Skills, the roster listing in the `delegate` tool definition and repository knowledge register one each; the order is the registration order, fixed by the composition root to today's order and guarded by the prompt snapshot tests.

**`ModelSelectionResolver`** — a model id that is not a plain `<provider>/<model>`. `apply_model_selection` keeps parsing the id, the current-binding shortcut and `apply_model_binding`, and asks the registered resolvers at the two places where it names recipes today. The providers package registers one.

| Method | Replaces |
|---|---|
| `owns(model)` | the `recipe:` prefix test of `session/recipes.rs` `reported_model_id`; the function stays in the kernel for `agent/handle/core.rs`, `announce_reported_window` and the `provider_changed` event, and asks the resolvers |
| `resolve(selection)`, asked before the current-binding shortcut | `querymt_recipes::document::parse_model_selector` and `SessionActor::apply_recipe_selection` |
| `redirect(selection)`, asked after the shortcut | the branch that runs a cached file with its default recipe (`RecipeService::default_recipe_for`) |

A selection carries the provider, the model part of the id, whether the node is this one (`SessionActor::is_local_node`) and whether the pair is the agent's own configured model (`SessionProvider::is_profile_model`). An answer is nothing, a binding to apply (the reported model id and the parameters) or a rejection. The kernel adds the system prompt and the reasoning effort to the parameters, as `apply_recipe_selection` does today.

`AgentError::RecipeRejected` is renamed `AgentError::Rejected`. It keeps its mapping to an invalid-params error with `data.error` and `data.message`; the error values (`recipe_not_downloaded`, `recipe_local_only` and the others) are produced in the providers package. With no resolver registered, every id is handled as `<provider>/<model>`.

### D7. `SessionActor` handles session work only

Target message set, about 20: `Prompt`, `SubmitSessionInput`, `DiscardQueuedInput`, `Cancel`, `PromptFinished`, `RunPhaseChanged`, `ScheduledPrompt`, `Shutdown`, `ShutdownForDelete`, `GetRuntimeStatus`, `GetRuntime`, `GetSessionControl`, `SessionDeliveryBarrier`, `SetMode`/`GetMode`, `SetLlmConfig`/`GetLlmConfig`/`SetSessionModel`/`SetProvider`, `SetReasoningEffort`/`GetReasoningEffort`, the tool-policy messages, the three interaction messages, and one `WithSession` message that runs a boxed closure with access to the session's state.

| Leaves the actor | Goes to |
|---|---|
| `SubscribeEvents`, `SubscribePeerEvents`, `UnsubscribeEvents`, `UnsubscribePeerEvents`, `VerifyAttachment`, `VerifyPeerAttachment`, `PeerShutdown`, `GetPeerLlmConfig`, `GetPeerFileIndex`, `ReadPeerFile`, `SeedPeerRun`, `PeerInteraction<_>` wrappers, fields `mesh` and `relay_forwarder_handles`, the link case in `on_link_died` | mesh gateway (D8) |
| `Undo`, `Redo` | worktree package, through `WithSession` |
| `apply_recipe_selection` and the recipe branches of `apply_model_selection` (functions, not messages) | providers package, through `ModelSelectionResolver` (D6) |
| `GetSessionSlashRegistry`, `ReloadSlashCommands` | skills package, as per-session extension state |
| `GetFileIndex`, `ReadRemoteFile`, `GetHistory`, `GetUserPrompts`, `GetEventStream*`, `GetSessionLimits`, `GetToolInventory`, `ProbeToolConfig` | plain reads on `LocalSession` that do not need the mailbox (they read the journal, the store or shared state) |

Per-session extension state is a typed map on the session runtime, created by `SessionObserver::session_started` and dropped with the session.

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

**G2. Message ids.** Every session message gets the id `querymt::session::<Name>` (today `querymt::<Name>`). A mixed pair of nodes then fails with "unknown message", which `mesh-actor-references` already reports as an incompatible build (specs/mesh-actor-references, "Session messages from older builds are not served"). `querymt::EventRelayActor`, `querymt::RelayedEvent` and `querymt::RelayLagged` keep their ids.

**G3. Wire types.** The mesh package defines `wire::{Prompt, SubmitInput, Cancel, …}` with serde and the ids. Kernel messages lose `Serialize`/`Deserialize`, `agent/messages.rs` `ForSession`, the `pass: Option<ModelPass>` fields, and the `#[serde(skip)] authority` fields. "Authority is never taken from the wire" then holds by construction: a kernel message cannot be decoded. `wire::Subscribe` carries a required relay reference and name; `after_source_seq` and the name-only form are gone (specs/remote-session-sync, "A subscription names its relay directly").

**G4. What the gateway owns.** The routes of `register_session_routes`, `agent/session_registry.rs` `SessionExports` and `LocalSessionExport`, the forwarder map, the `MeshHandle`, the subscription handlers, `PeerTurn` construction, the LLM-config redaction of `GetPeerLlmConfig`, and the shareable-path check of the file routes (`agent/file_proxy.rs`).

**G5. Calls do not pass through the gateway's mailbox.** A route closure calls `LocalSession` directly, as `remote_actor_impl.rs` `ask_local` calls the session actor today. Only the forwarder map is changed through the gateway's mailbox.

**G6. Lifetime.** One gateway per exported session, created synchronously in the `SessionObserver::session_registered` callback so the node manager can read its id for the handoff straight after registration. The gateway watches the session's shutdown one way and then withdraws its routes, deregisters its names and stops. It is not linked with `ActorRef::link`: `SessionActor::on_link_died` stops the session when a linked actor dies abnormally, which the test `only_observer_link_failures_are_isolated` asserts for unrelated actors.

**G7. Liveness before every call.** Each route closure checks that the session is alive and answers "actor not running", not delivered, otherwise (specs/mesh-actor-references, "A session reference ends with its session"). This covers the time between the session stopping and the gateway's withdrawal.

**G8. Delivery certainty.** `LocalSession` exposes calls with a mailbox timeout and a reply timeout and a typed error that separates "not running", "not delivered", "outcome unknown" and a handler error, so `remote_actor_impl.rs` `ask_local`'s mapping to `SharingRejection` is kept exactly.

**G9. Subscription replacement.** The new forwarder subscribes to the fanout before the old one is dropped (specs/remote-session-sync, "Replacing a subscription loses no events").

**What stays in the kernel:** `SessionDeliveryBarrier` (it publishes a marker in the session's own sequence and is unrelated to subscriptions), the interaction handlers (they read the running turn; their peer scoping goes through `TurnPrincipal::interaction_scope`), and a `shutdown(authority)` that replaces `PeerShutdown`.

**Test seams.** The test-only route registration in `SessionActor::on_start` and `EventRelayActor::on_start` is removed. The mesh test fixture composes the mesh extension, whose observer creates gateways as in production.

**Alternatives considered:**
- *A marker type with no actor.* Rejected: registration needs a live `ActorRef<A: RemoteActor>`; avoiding it means using kameo internals.
- *`impl RemoteActor for SessionActor` in the kernel behind a feature.* Rejected: it brings `kameo/remote` and libp2p into the kernel build and leaves the peer messages, the mesh fields and the wire types in the actor.
- *A gateway that outlives its session and loads it on demand.* Deferred: it changes when a reference goes stale, which `mesh-actor-references` specifies.

### D9. `SessionEndpoint` replaces `SessionActorRef`

`agent/remote/actor_ref.rs` `SessionActorRef` is an enum with a `cfg(feature = "remote")` variant and 66 gated sites. It becomes an object-safe kernel trait with the operations both sides support (prompt, input, cancel, mode, model, history and event chunks, interactions, runtime status, delivery barrier, shutdown). `LocalSession` implements it in the kernel; `RemoteSession` implements it in the mesh package over `wire::*`.

Operations that only a local session has (`runtime()`, `tool_inventory()`, `with_session`) are on `LocalSession` only, which removes arms that today return an error for the remote variant.

The registry stores `Arc<dyn SessionEndpoint>` plus, for local sessions, the `LocalSession`. Remote attachments (`InstalledRemoteAttachment`, `PreparedRemoteAttachment`, the connect gates and cooldowns in `agent/handle/remote_connect.rs`) are mesh extension state keyed by session id; the kernel registry asks the registered `EndpointResolver` for a session it does not host.

### D10. Configuration stays one data package

`querymt-agent-config` holds every section type (`config/single.rs` `SingleAgentConfig`, `config/quorum.rs` `QuorumConfig`, `config/mesh.rs` `MeshTomlConfig`, hooks, dotagents and middleware entries), loading, validation and the JSON schema, exactly as now. It depends on no kernel or feature package; types it uses from them today (`agent/core.rs` `ToolPolicy`, `ToolConfig`, `SnapshotPolicy`, `agent/mcp.rs` `validate_mcp_server`, the `skills`, `hooks`, `dotagents` and `worktree` config types) move into it or below it first, following the "Definitions that move down" table of `split-agent-runtime-crate` D3.

The composition root passes each extension its typed section. A `[mesh]` section in a build without the mesh package is handled by the root the way the runtime handles it today (specs/agent-extensions, scenario "Mesh section in a build without the mesh feature").

**Alternative considered:** extensions claim top-level sections at load time and the schema is assembled from them. Rejected for this change: `deny_unknown_fields` errors and the published schema would change, and the proposal keeps configuration behaviour fixed.

### D11. Event projection is split, the vocabulary is not

`AgentEventKind` and the journal stay as they are. `acp/shared.rs` `AcpLiveEventTranslator` keeps the cross-cutting state (run tracking, cursors, usage projection) and asks the registry for the projector of an event kind. A projector is `fn(&AgentEvent, &mut ProjectionCtx) -> Projection`, registered for a set of kinds by the package that owns them: delegation kinds by delegation, compaction and tool kinds by the kernel, mesh kinds by the mesh, skill notices by skills. A kind without a projector produces no update, as an unmatched kind does today.

The guard is the existing translator tests, which move with the code (`acp/shared.rs` `tests` and `session_update_tests`, `acp/subagent_updates_tests.rs`, `acp/cursor_updates_tests.rs`, `acp/session_core_conformance.rs`), plus one new replay comparison. No recorded journal exists in the repository today, so task 8.1 records one from a scripted session that covers every event kind with a projector, stores its update sequence, and compares against it after the split.

### D12. Tests

- Tests move with their file and stay unit tests of the package that receives the file.
- A test that needs a package its own does not depend on moves to the lowest package that sees everything it uses; if that is no feature package, it becomes an integration test in `crates/agent/tests/it/`, next to the existing ones (`lan_mesh_capabilities.rs`, `dotagents_runtime_e2e_test.rs`).
- `test_utils/` becomes `querymt-agent-testkit`, a normal package used as a dev-dependency, so helper code is compiled once and not as part of each package's test build. Feature-specific fixtures (`agent/remote/test_helpers.rs`) stay with their feature behind its `test-support` feature.
- The recipe tests that start a session (`session/recipes.rs` `select_tests` and `cached_tests`) move with their file to the providers package and keep their assertions. They are the guard for `ModelSelectionResolver`.
- **Invariant:** the sorted test names from `cargo nextest list` over all agent packages, with the binary id and module path prefix removed, equal the baseline after every phase, except for tests listed by name under the task that deletes or replaces them.

### D13. Features, dependencies and special builds

- The kernel has no `remote`, `oauth`, `plugin-loaders` or `api` feature. `kameo` is used without `remote`; `libp2p` and `querymt-remote/kameo-mesh` are dependencies of `querymt-agent-mesh` only.
- `querymt-recipes`, and its `test-support` feature as a dev-dependency, move from the runtime's `Cargo.toml` to `querymt-agent-providers`. The kernel has no path to it.
- `querymt-agent` features select packages: `remote = ["dep:querymt-agent-mesh"]`, `oauth` forwards to `querymt-agent-providers/oauth`, `plugin-loaders` to `querymt-agent-providers/plugin-loaders` and `querymt/dynamic-plugins`, `api` gates the WebSocket server as today. `cfg(feature = "remote")` remains only in the composition root and in the bindings.
- No new external dependencies. Each new `Cargo.toml` takes the subset of `crates/agent-runtime/Cargo.toml` its code uses; versions used by more than one package move to `[workspace.dependencies]`. `cargo hakari generate` and `manage-deps` are rerun.
- `wasm32-wasip1` provider plugins: no agent package is in a provider's dependency closure; `cargo build -p qmt-openai --release --target wasm32-wasip1` is run once at the end as proof.
- `querymt-agent-py` and `querymt-mobile-ffi` use `querymt_agent::` paths; they are updated in the phase that changes a path they use and built in every phase.
- `querymt-gpui` (native and `wasm32-unknown-unknown`) depends on `querymt-agent-session-core` and `querymt-agent-protocol-types`, not on the runtime; typeshare output is compared byte for byte.

### D14. Method: seams in place, then renames

Same method as `split-agent-crate` D2 and `split-agent-runtime-crate` D2:
1. Introduce the seam inside `crates/agent-runtime` and move the feature behind it while it is still one crate.
2. Move the files with a commit that contains only `git mv`, so open branches rebase through renames.
3. Add the `Cargo.toml`, the registration in the composition root, and CI and alias entries.

`querymt-agent-runtime` is renamed to `querymt-agent-kernel` when the last feature has left it.

```mermaid
flowchart TD
  P1[1 Baseline and boundary check] --> P2[2 Registry, router, capabilities]
  P2 --> P3[3 SessionGateway in place]
  P3 --> P4[4 SessionEndpoint and TurnPrincipal<br/>no cfg remote in kernel files]
  P4 --> P5[5 Extract mesh]
  P2 --> P6[6 KernelContext and Runtime diet]
  P6 --> P7[7 Extract worktree, delegation, skills,<br/>dotagents, hooks, scheduler, providers, middleware]
  P5 --> P8[8 Extract ACP, config, testkit;<br/>rename kernel; remove runtime]
  P7 --> P8
  P8 --> P9[9 Enforcement, measurement, docs, downstream]
```

Phases 3 to 5 (mesh) and 6 to 7 (the other features) are independent after phase 2 and can run in parallel. Within phase 7 the order is worktree, delegation, then the rest in any order, because of the edges in D1. In phase 6, the model selection seam starts after `add-model-recipes` group 15 has landed (proposal, Coordination).

### D15. Enforcement

`scripts/check-agent-kernel.py`, run in CI, fails when:
- the kernel's production lines (lines before a file's first `#[cfg(test)] mod`) exceed the budget in `scripts/agent-kernel-allowance.json`;
- a kernel file contains one of the words `mesh`, `peer`, `delegat`, `worktree`, `skill`, `schedul`, `dotagent`, `hook`, `recipe` outside comments, beyond the per-word count in the allowance file;
- a feature package's `Cargo.toml` has a dependency on another feature package that the allowance file does not list.

The allowance file starts at the measured values and is only ever lowered. The budget ends at 25k lines and the word counts at the values recorded in task 9.2. During phases 2 to 7 the script runs on the kernel file list from D1 inside `crates/agent-runtime`.

### D16. Measurement

`scripts/measure-agent-edit-loop.sh`, two runs each, same machine, with date and `rustc -V`, recorded in tasks.md:
- before (phase 1): the table of `split-agent-runtime-crate` task 1.1 is reused if `rustc -V` is unchanged, otherwise rerun;
- after phases 5, 7 and 9: a shift probe in one file each of the kernel, the mesh, delegation and ACP, with that package's `t-<pkg> --no-run` and `cl-<pkg>`, and the root's `cargo t-agent --no-run`; wall time, peak RSS, largest process;
- first build of `cargo t-agent --no-run` in a fresh worktree.

## Risks / Trade-offs

- [The gateway changes the remote identity of every session in one commit] → It is done in place in phase 3, behind the existing mesh tests, before any file moves. The eight tests that pin subscription behaviour (four in `agent/session_actor.rs`, two in `agent/remote/tests.rs`, two in `agent/handle/remote_connect.rs`) move to the gateway and keep their assertions.
- [A route closure that calls the session directly could reorder two requests from one peer that today queue in one mailbox] → Calls that go to the actor still queue in its mailbox in arrival order; only subscription state and plain reads leave it. Task 3.7 adds an ordering test for prompt, steer and cancel from one peer.
- [Trait objects on the turn path: principal, interceptors, wait sources, prompt contributors] → All are per turn or per stage, none per token. `crates/agent/benches/turn_step.rs` is run before phase 2 and after phases 4 and 7.
- [`with_session` closures let a feature reach into session state and rebuild the coupling] → The closure gets a narrow `SessionState` view, not `&mut SessionActor`; the kernel check counts its users and the allowance only goes down.
- [`rt.extension::<T>()` becomes a service locator] → It only resolves across a Cargo dependency edge, and the edges are limited by D1 and checked by D15.
- [The kernel budget is missed because MCP, compaction and elicitation are large] → Today the MCP files (`agent/{mcp,mcp_server_change,mcp_server_set,session_mcp}.rs`) are 1.9k lines with tests, compaction (`session/compaction.rs`, `agent/execution/maintenance.rs`) is 1.8k production lines and `elicitation.rs` 1.6k. If the kernel ends above 25k, task 9.2 records the measured size and the three largest files, and the budget is set there; extracting them is a follow-up, not part of this change.
- [Feature packages still rebuild when the kernel's public surface changes] → Inherent to a star. The kernel's surface is kept to the traits and handles in D2 to D9; phase 9 reports how often the kernel was edited during phases 5 to 8.
- [Prompt text or cache prefix changes when contributors are reordered] → Registration order is fixed in the root to today's order; the existing prompt and cache-prefix tests (`agent/execution/prefix.rs`, `agent/prompt_usage_tests.rs`) are the guard.
- [Capabilities list changes break a client that treats an unknown method as an error] → The additions are methods that were already served. `querymt-gpui` and `qmacp` manifests are checked in task 9.6.
- [Merge conflicts with eleven open changes] → In-place seam commits are small; move commits are renames only; mesh work starts after `feat/gpui_mesh` lands.
- [`add-model-recipes` groups 13 to 19 keep editing the recipe files and the session actor's model selection] → The selection seam (task 6.8) waits for group 15. Before that, tasks 2.2 and 2.3 only change how the recipe methods are registered and where the download state lives.
- [The selection seam changes which check runs first when a model is picked] → The resolver is asked at the two places where the actor names recipes today, in the same order. The 13 tests of `select_tests` and the 3 of `cached_tests` in `session/recipes.rs` pass without an assertion change.
- [Log filters on module paths change] → `agent/remote/mod.rs` `log_target_tests` is copied to each package and asserts its prefix; docs and `CHANGELOG.md` list the new prefixes.
- [Items become `pub` only because they cross a package boundary] → They are marked `#[doc(hidden)]` and counted per package; task 9.3 narrows or documents each.
- [Twelve new packages add `Cargo.toml`, CI and alias upkeep] → One table in `scripts/ci-agent-affected.sh` drives path filters, clippy and coverage flags; aliases follow one pattern.

## Migration Plan

Nothing to deploy and no data to migrate: no session DB, configuration or typeshare change.

- **Mesh:** nodes must run builds from the same side of phase 3. A mixed pair reports an incompatible build. `CHANGELOG.md` says so under "Unreleased", and the phase lands in one release.
- **Rust users of `querymt_agent`:** paths change in the phases that move code; the workspace's own users (`querymt-cli`, `querymt-agent-py`, `querymt-mobile-ffi`, examples, benches) are updated in the same commit.
- **Rollback:** each phase is one PR or a short series and can be reverted on its own; a rename commit reverts cleanly. Reverting phase 3 restores the old message ids and therefore mesh compatibility with older builds.

## Open Questions

- **Does delegation to a peer need more than `EndpointResolver` and the two routing tools?** `delegation/` names `agent::remote` 30 times, tests included. Task 7.3 lists the production sites before the delegation move; if one needs a new kernel trait, it is added to D6 and the task list gains one seam task. The package boundary does not change.
- **Does a pinned artifact that becomes a provider need more than `Extension::start`?** `add-model-recipes` D15 (not implemented yet) registers trusted pins with `PluginRegistry` at start-up and on `querymt/refreshModels`, and registers none under a profile with locked providers. The profile is known to the composition root (`profile_host.rs`). Task 6.8 records what group 15 added and whether the providers extension must be given the profile's provider mode when it is composed.
- **Final kernel budget.** Set from the measurement in task 9.2.
