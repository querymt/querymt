# Design

## Context

See proposal.md (Why). The current state that shapes the approach:

- **Resume ignores servers of a running session.** `LocalAgentHandle::resume_session_in_runtime` (crates/agent-runtime/src/agent/handle/send_agent_lifecycle.rs) returns the live `SessionActorRef` from `session_registry::live_session` before the materializer runs, and `SessionMaterializer::prepare_resume_session` (crates/agent-runtime/src/agent/session_materializer.rs) has the same early `PreparedSessionResult::AlreadyRegistered` return. `req.mcp_servers` is only read for sessions that are not running.
- **Server lists are merged early.** `SessionMaterializer::resolve_mcp_inputs` merges agent config servers, `.agents/mcp.json`, request servers and attachment sources into `server_configs`; a request server replaces an agent server of the same name in place. `PreparedSession.mcp_servers` keeps only the merged list. Nothing remembers which servers came from the client.
- **Most of a per-server swap already exists.** `protocol::start_mcp_server` (crates/agent-runtime/src/agent/protocol.rs) connects one server. `McpToolState::replace_server` (crates/agent-runtime/src/agent/core.rs) atomically replaces one server's tools and skills, and `McpClientHandler::on_tool_list_changed` (crates/agent-runtime/src/elicitation.rs) already uses it on a live session. Tools are read again for every model call by `AgentConfig::collect_tools` (crates/agent-runtime/src/agent/agent_config.rs). The only fixed part is `SessionRuntime._mcp_services`, a plain map set once by `materialize_session_actor`.
- **Tool name collisions between MCP servers depend on connect order.** `replace_server` keeps the first provider of a name and drops the other server's tool from the snapshot, so the snapshot cannot say which tools were hidden, and the loser does not get the name back when the winner leaves.
- **Prompts are serialized by a permit.** A run holds `SessionRuntime.execution_permit` (a one-permit semaphore) from start to the end of its cleanup; a new prompt waits for it in `acquire_execution_permit_with_timeout` (crates/agent-runtime/src/agent/session_actor.rs) and emits `SessionQueued` after 100 ms.
- **Only auth failures are skipped, and nothing limits a connect.** `build_mcp_state` turns auth-required/unavailable errors into `SkippedMcpServer` (crates/agent-runtime/src/control/notifications.rs) and returns every other error. There is no timeout around start, handshake or tool listing. Skipped servers reach clients through `_meta.querymt.skippedMcpServers` on new/load (`SKIPPED_MCP_SERVERS_META_KEY`, crates/agent-runtime/src/agent/handle/core.rs) and through `querymt/session/mcpAuthRequired` (`acp::shared::mcp_auth_required_notification`, emitted from `AgentEventKind::McpServerAuthRequired` in `AcpLiveEventTranslator` and acp/stdio.rs). `handle_resume_session` does not add the `_meta` today.
- **The session event carries secrets.** `SessionMaterializer::finalize_session_with_index` persists `AgentEventKind::SessionConfigured` with `McpServerConfig::server_info` (crates/agent-core/src/config/mcp.rs), which copies env values, header values, arguments and the full URL of every server into `McpServerInfo` (crates/agent-protocol-types/src/events.rs).
- **Remote sessions never see client servers.** `handle_resume_session` sends bookmarked sessions to `resume_bookmarked_remote_session`, which does not read `req.mcp_servers`; the mesh messages `CreateRemoteSession` and `ResumeRemoteSession` (crates/agent-runtime/src/agent/remote/node_manager.rs) carry no server list.
- **Sessions live in more than one registry.** A session can run in a profile runtime (`bound_session_handle`) or in a member's registry (`member_hosting_session`, handle/session_control.rs); `session_is_busy` shows the lookup order.
- **Tool collection skips whole sources.** `collect_tools` does not walk MCP or provider tools when the tool policy excludes them, the first source to claim a name wins, and a claimed but disallowed tool still shadows later sources. For a local, unrestricted turn `TurnEnv::allows_workflow_tool` (execution/turn.rs) filters nothing.
- **Desktop.** The `+` menu is `ui::start::add_menu` (crates/querymt-gpui/src/ui/start.rs), generic over `AttachmentHost` and used by the start page (`QmtApp`) and `SessionPane` (ui/session_view.rs). Requests carry `"mcpServers": []` in `store::launch::new_session_params`, `session::open::OpenSession::load` (session/open.rs) and store/fork.rs. Forking is `session/fork`, which only writes the fork to the database; the fork is started by the `session/load` that opens it. App state is `state.json` under `dirs::config_dir()/querymt-gpui` (store.rs). Skipped servers are handled by store/mcp_notice.rs, where a response replaces the session's list. Feature gating uses `CapabilitiesInfo` (`control::capabilities::get_capabilities`) and the per-session caps built in store.rs.
- **Secrets.** `querymt_utils::secret_store` initializes the native `keyring-core` store (macOS Keychain, Windows Credential Manager, Linux Secret Service / systemd credentials / keyutils with `QMT_SECRET_STORE` preference) and uses service name `querymt`. querymt-utils depends on `querymt-workspace-hack`, and querymt-gpui is deliberately outside the workspace-hack (.config/hakari.toml), so the desktop app cannot depend on querymt-utils.

## Goals / Non-Goals

**Goals:**
- A server change touches only the servers that changed. The session actor, its approvals and its other connections stay as they are.
- One connect routine for session start and for a change on a running session.
- One source of truth for "which tools does this session offer": the inventory and the turn use the same computation.
- No secret values in desktop state files, agent logs, events or session history written from now on.

**Non-Goals:**
- Reconnecting agent-provided servers on resume, except giving back one that a client server overrode.
- Rewriting stored `session_configured` events.
- Forwarding client servers to the owner of a remote session.

## Decisions

### D1. A server change is applied in place, under the session's execution permit

`resume_session_in_runtime` keeps the live-session shortcut only when the plan from D2 is empty. Otherwise:

```mermaid
sequenceDiagram
    participant C as Client
    participant H as LocalAgentHandle
    participant M as SessionMaterializer
    participant R as SessionRuntime
    C->>H: session/resume (mcpServers)
    H->>M: lock_session(session_id)
    H->>H: validate list (D2)
    alt invalid
        H-->>C: error, session unchanged
    end
    H->>R: plan = diff(current servers, requested servers)
    alt plan is empty
        H-->>C: ResumeSessionResponse + skipped servers
    end
    H->>R: try to take execution_permit
    alt permit is held (a run is in progress)
        H-->>C: error "MCP servers can only change while the session is idle"
    end
    H->>H: connect each server of the plan (D5), nothing published yet
    alt an agent-provided server failed
        H->>H: close the new connections
        H-->>C: error, session unchanged
    end
    H->>R: commit: publish new, remove dropped, record client list
    H->>H: close replaced and dropped connections
    H-)C: querymt/session/toolsChanged (D7)
    H-->>C: ResumeSessionResponse + skipped servers
```

- **Where it runs.** In the request's task in `resume_session_in_runtime`, not in the session actor's mailbox, so cancel and status messages are answered while a slow server connects. The handle reads the session's `Arc<SessionRuntime>` through a new session actor message (agent/messages.rs); local actors only.
- **Idle check and exclusion are one step.** `execution_permit.try_acquire_owned()` fails while a run holds the permit, which is the idle-only rejection. While the change holds it, a prompt waits in `acquire_execution_permit_with_timeout` and starts afterwards with the new tools (spec "Prompt during a server change").
- **Serialization with load, resume and delete.** The per-session guard from `SessionMaterializer::lock_session` is held from before the live-session check to the answer, so a concurrent load, resume or delete of the session waits.
- **Connect, then commit.** The body of the server loop in `build_mcp_state` becomes `connect_server`, which starts one server, lists its tools and skills and returns them without touching `McpToolState`. `build_mcp_state` calls it and publishes per server, as today. The change connects every server of its plan first and commits afterwards in one `McpToolState` update, so a reader sees the old server set or the new one. A list-changed notification for a server that is not published yet marks its pending connection stale, and a stale connection is listed again when it is published.
- **Failures.** A client-supplied server that fails is skipped (D5) and the change continues. An agent-provided server is connected only when a client server that overrode it was removed; if that fails with an error that would fail session setup, the new connections are closed and the resume fails before anything was committed (spec "Restoring the agent-provided server fails").
- **Closing.** Replaced and dropped connections are closed with `RunningService::close_with_timeout` after the commit; a stdio child ends with its connection.
- **What does not happen.** No actor is stopped or started, so `session_grants`, `skill_grants`, mode, model and control state are untouched, no `session_start` / `session_end` hook runs, and `SessionCreated`, `ProviderChanged` and `SessionConfigured` are not emitted again. The next turn's `ToolsAvailable` records the new tool set in history when it differs from the previous turn's.
- **Managed checkouts.** A new stdio server runs in `SessionRuntime.cwd` when `SessionRuntime.managed_checkout` is set, as at materialization.

*Alternative:* restart the session actor through the resume path (the first version of this design). Rejected: it respawns agent-configured servers and loses their state, drops session approvals, writes `SessionCreated` / `ProviderChanged` / `SessionConfigured` and runs `session_start` again, leaves the session unregistered for a moment, and leaves it unloaded when any server fails or hangs during the restart.

*Alternative:* run the change inside the session actor. A slow connect would block cancel and status for the whole session.

*Alternative:* wait for the turn to finish instead of rejecting. The desktop app already holds changes until idle; rejecting keeps the agent simple and the error tells other clients what to do.

### D2. The runtime records where each server came from

`SessionRuntime._mcp_services` is replaced by a server set behind a mutex that is never held across `.await`:

- `base`: the servers that do not come from the client (agent config, `.agents/mcp.json`, attachment sources), as `resolve_mcp_inputs` merges them before request servers are applied;
- `client`: the request's `mcpServers`, as received;
- the live connections by server name (today's map, now replaceable).

`resolve_mcp_inputs` returns `base` and `client` separately. One function, `effective_servers(base, client)`, applies today's merge rule (a client server replaces a base server of the same name in place, else it is appended) and is used at session start and by the change. Giving back an overridden agent server (spec "Override removed") falls out of it: the effective entry of that name changes back to the base settings.

- **Plan.** Servers are compared by name on `McpServerConfig::from_acp` values, where env and headers are maps and arguments are an ordered list (spec "Same list in another order"). To connect: servers that are new or whose effective settings changed, and client-supplied servers that are unchanged but skipped or closed (`RunningService::is_closed`). To remove: names no longer in the effective list. An empty plan is the shortcut.
- **Validation** is one function used by new, load and resume, and it runs before anything is connected: duplicate names (`-32602`), `McpServerConfig::from_acp`, `validate_mcp_server`, the OAuth declaration check (`McpConnectContext::resolve_oauth`) and, for managed checkouts, `SessionMcpAttachmentSource::validate_workspace_roots` on the new effective list. Whatever it rejects is a request error, never a skipped server.
- The client list holds env and header values. It exists in memory only and is never persisted, logged or put in an event (D11).
- `.agents/mcp.json` and attachment sources are not read again for a change; `base` is what materialization resolved.

### D3. MCP tool state keeps one tool list per server

`McpToolSnapshot` gains `servers`: per server, in session server order, the tools that server provides. The order is the effective list (D2) followed by preconnected peers. `tools` and `tool_defs` are derived from it: the first server in order that provides a name wins. `McpToolState` gets `publish_server`, `remove_server` and an order update next to `replace_server`, which now replaces one entry and derives again. `remove_server` also drops the server's skills, its `skill_servers` peer, its OAuth mark and its skipped entry; the skipped list becomes updatable per server (`set_skipped_servers` writes the whole list once today).

This gives a precedence that does not depend on when a server was connected (spec "Same precedence after a server was attached later"), lets the inventory name MCP tools hidden by another MCP server (D6), gives per-server tool counts, and returns a name to a server when the server that hid it leaves.

*Alternative:* keep the flat maps and let the first connected server win. A session would then offer different tools after a reload than after an in-place attach of the same servers.

### D4. Remote-hosted sessions: the resume proceeds and the servers are reported

In `handle_resume_session`, the `remote_owner_bookmark` branch (feature `remote`) keeps calling `resume_bookmarked_remote_session`. When `req.mcp_servers` is not empty, the response gets `_meta.querymt.skippedMcpServers` with one entry per requested name: kind `unsupported_remote` and the error "MCP servers cannot be attached to sessions hosted on another node". No notification is sent and the list is not validated beyond reading the names. `session/new` and `session/load` for remote sessions are unchanged.

*Alternative:* reject the resume. A client that sends its configured servers on every resume can resume remote sessions today and could not afterwards.

*Alternative:* forward the servers to the owner. `ResumeRemoteSession` carries none, so this needs a new mesh message (an older owner must reject it instead of ignoring it), and a stdio command would run on the owner's machine. Left for a later change (Open Questions).

### D5. Client-supplied connection failures are skipped, with a time limit

`connect_server` is told whether the server is client-supplied. For a client-supplied server:

- any error after validation (process start, transport, handshake, tool listing) becomes `SkippedMcpServer` with kind `connect_failed` and the scrubbed error text (D11), and emits the existing `McpServerAuthRequired` event so the existing notification path carries it;
- start, handshake and tool listing together run under a fixed 60-second limit (`CLIENT_MCP_CONNECT_TIMEOUT`). On expiry the pending connection is dropped, which ends a started stdio child, and the server is skipped with an error stating the limit.

Agent-provided servers keep returning the error and have no limit.

- `SkippedMcpServer` and `McpAuthRequiredNotification` gain `kind: SkippedMcpKind` (`auth_required` | `auth_unavailable` | `connect_failed` | `unsupported_remote`), `#[serde(default)]` to `auth_required` for older payloads. `provider_id` stays filled (`mcp:<server>`) to keep the wire shape; clients use `kind` to decide whether sign-in helps. `AgentEventKind::McpServerAuthRequired` (crates/agent-protocol-types/src/events.rs) gains the same field with `#[serde(default)]`.
- `handle_resume_session` adds `_meta.querymt.skippedMcpServers` from `McpToolState::skipped_servers` on every resume of a local session: cold start, change and shortcut. The desktop app replaces its list from a response, so a response without the entry would clear a server that is still skipped.

*Alternative:* skip every failing server, including agent-configured ones (ACP v2 SHOULD). Rejected for now: it changes behaviour for every existing configuration; flagged as a follow-up.

*Alternative:* a configurable limit. It needs a config key with schema, parse tests and docs for a value nobody asked to tune.

### D6. One tool inventory computation

`AgentConfig::collect_tools` is split into `AgentConfig::tool_inventory(...) -> ToolInventory` and a thin `collect_tools` that returns `inventory.offered`. The inventory walks the three sources in the order of today's `collect_tools` (built-in, MCP, provider) and, unlike today, also walks a source the tool policy excludes:

- a tool of an excluded source is `denied` and claims no name;
- a tool whose name is already claimed is `shadowed { by }`, whether or not it is also denied;
- otherwise the tool claims its name and is `offered` when the tool config allows it (and, with D12 in the follow-up change `turn-session-tools-off`, the session has not turned it off), `denied` when the tool config does not allow it, else (D12) `disabled`.

MCP tools are walked per server in `McpToolSnapshot.servers` order (D3), so a tool hidden by another MCP server is reported with that server as the source. The offered result is the same as today's, because today's snapshot already holds only the winning MCP tools.

The session actor answers a new `GetToolInventory` message by calling `tool_inventory` with its current model provider, `tool_config` and `tool_set`. A local turn filters nothing through `allows_workflow_tool`, so there is no third reason. Because the turn and the inventory share the function, spec "Inventory matches the next turn" holds by construction and is pinned by a test.

Server rows come from the D2 server set: origin `client` for names in `client`, status `skipped` for entries of `McpToolState::skipped_servers`, `disconnected` when `RunningService::is_closed` reports a closed connection, else `connected`; the tool count is the length of the server's entry in `McpToolSnapshot.servers`.

The ACP method `querymt/session/tools` is registered in handle/ext.rs and in `querymt_session_id_from_request` (acp/shared.rs) for session ownership. It finds the session the way `session_is_busy` does: the bound profile runtime, then a member that hosts it, then the handle's own registry. A session that is not found, or whose reference is remote (`SessionActorRef::is_remote`), gets `-32002`; nothing is materialized. Payload types live in `control::tool_inventory` with `#[typeshare]`, camelCase on the wire to match other `querymt/session/*` responses.

### D7. `toolsChanged` is a hint carried by a new ephemeral event

`AgentEventKind` gains `ToolsChanged` (crates/agent-protocol-types/src/events.rs), classified `Durability::Ephemeral` for the reason given there for `SlashCommandsChanged`: the inventory is authoritative, and a durable kind would make stored sessions unreadable for older loaders. It is emitted

1. after the commit of a server change (D1),
2. by `McpClientHandler::on_tool_list_changed` after `replace_server`,
3. in `transition_before_llm_call` (execution/transitions.rs) next to `ToolsAvailable`, when the offered set's hash changed.

`AcpLiveEventTranslator::translate_notifications` (acp/shared.rs) and the stdio forwarder map it to `querymt/session/toolsChanged { session_id }`, next to the `McpServerAuthRequired` mapping. After 1 or 2 the next turn's hash differs, so 3 sends one more hint for the same change; clients read the inventory again, which is idempotent.

*Alternative:* map `ToolsAvailable` only. The notification would arrive with the next prompt, so an open tools view stays stale after a server announced new tools.

### D8. Capability flags

`ControlFeatureInfo` gains `session_mcp_replace: bool` (`#[serde(default)]`), set to `true`. `get_capabilities` adds `querymt/session/tools` to `methods` and `querymt/session/toolsChanged` to `notifications`.

### D9. Shared native keyring store for the desktop app

Move the store selection of `querymt_utils::secret_store` (`init_native_store`, the Linux `secret_service` / `systemd` / keyutils backends and the `QMT_SECRET_STORE` preference) into a new crate `querymt-keyring-store` (crates/keyring-store) that only depends on `keyring-core` and the platform stores, with the same features (`zbus-secret-service`, `systemd-credentials`). `querymt-utils` (`secret-store` feature) depends on it and keeps its public `SecretStore` API unchanged. The new crate is listed in hakari `final-excludes` so it carries no workspace-hack dependency.

`querymt-gpui` depends on `querymt-keyring-store` under `cfg(not(target_family = "wasm"))` with default features, and uses `keyring_core::Entry` with service `querymt-gpui` (the name of its config directory; `querymt` is the agent's service) and account `mcp-server/<server-id>`. One entry per saved server holds a JSON object `{ "url", "args", "env": {name: value}, "headers": {name: value} }`. All keyring calls run on the background executor.

- Versions: `keyring-core` 1.x and the platform store crates already in Cargo.lock (keyring-core 1.1.0, apple-native-keyring-store 1.0.2, windows-native-keyring-store 1.1.0, linux-keyutils-keyring-store 1.0.0, secret-service 5.2.0), workspace-level entries so querymt-utils, querymt-keyring-store and querymt-gpui share them. querymt-mobile-ffi keeps its direct `keyring-core` dependency.
- Provider crates (wasm32-wasip1) do not depend on querymt-utils' `secret-store` feature, so they are unaffected; checked in tasks.

*Alternative:* plain `state.json` with a warning. Rejected by the user. *Alternative:* querymt-gpui depends on querymt-utils directly: pulls the workspace-hack and host features into the desktop build. *Alternative:* only macOS/Windows stores in the desktop app: Linux would have no persistent store (keyutils is session-scoped).

### D10. Desktop state and flow

Store additions (store.rs, new store/mcp_servers.rs):

- `SavedMcpServer { id, name, transport: Stdio { command, env_names } | Http { host, header_names } }` in `state.json` (`mcp_servers`). The URL, arguments and all values are only in the keyring (D9).
- `session_mcp: HashMap<String /*agent*/, HashMap<String /*session*/, Vec<String /*server id*/>>>` in `state.json`. Ids, not names, so a rename keeps the attachment.
- In memory: the pending selection and the resume in flight per session, and the last inventory per session. Chips of applied servers are drawn from the inventory's server rows.

Building `mcpServers`: for each attached id that still exists, read its keyring entry (cached in memory for the app's lifetime after the first read) and produce the ACP `stdio` / `http` object. A server whose entry is missing or unreadable is left out and shown with "secrets unavailable". `new_session_params` and `OpenSession::load` take the list instead of `[]`. Sessions hosted on another node always get `[]`.

```mermaid
stateDiagram-v2
    [*] --> Applied
    Applied --> Sending: selection changed, session idle
    Applied --> Pending: selection changed, turn running
    Pending --> Pending: selection changed
    Pending --> Applied: idle and selection == applied
    Pending --> Sending: idle and selection != applied
    Sending --> Reconciling: resume answered (ok or error) or connection lost
    Reconciling --> Applied: inventory read, attached = what the agent reports
    Reconciling --> Applied: inventory failed, selection from before the change
```

- Idle detection uses the session view's run state already used by the composer (`view.running()`). Only one resume per session is in flight; a newer selection waits for it.
- "Selection changed" has four sources that share this machine: the `+` menu, a chip's retry (same list, sent again), a saved server edited while attached to an open session, and the follow-up after `session/load`.
- **After `session/load`.** When the session has attached servers, the app sends the same list through `session/resume` (a no-op on the agent when the session was started by this load). When it has none, it sends no resume and only reads the inventory, so servers another client attached stay and can be shown.
- **Servers attached elsewhere** are inventory rows with origin `client` whose name matches no attached saved server. They get a read-only chip. The next change from this app replaces the agent's list, so the app asks for confirmation naming them first.
- **Fork.** `start_fork` (store/fork.rs) copies the source's `session_mcp` entry to the fork's id when `session/fork` answers. `fork_params` keeps `"mcpServers": []`, because the agent does not start the fork; the `session/load` that opens it carries the list.

UI (follow the gpui-kit Design Guides; review checklist before finishing):

- `add_menu` takes an optional MCP section through a new `McpHost` trait implemented by `QmtApp` (start page selection) and `SessionPane`. Items: "Attach files", then directly (no separator, no group label; review of 6.7) one checkable `PopupMenuItem` per saved server (connectors are not listed: review of 6.7, they are found in the picker, D13), "Add MCP server…", "Show tools". There is no "Manage MCP servers…" item (review of 6.7): the list is managed in Settings → Connectors, so `McpHost` has no `manage_mcp`. Disabled items carry their reason as a muted label above them (D8 flag missing hides them). "Show tools" brings no separator of its own either.
- "Add MCP server…" opens a picker dialog (ui/mcp_servers.rs): a search input over the saved servers and connectors (name, command or URL host, a check on attached ones) and a "New server…" button that opens the add form. Choosing a server goes through the same path as the menu item (`request_selection` for a session, with the replace confirmation of 6.5; `toggle_launch_mcp` on the start page) and closes the picker. With no saved servers and no connectors the form opens directly. The menu keeps the inline checkable items of the saved servers for quick toggling; the picker is where the user finds a server in a long list, and the only place that lists connectors. A connector the session's profile provides is shown there as attached ("from profile") and choosing it does nothing.
- Chips: a row above the file attachment strip, distinct from file chips, with state from the pending selection, the resume in flight and the inventory server rows. Skipped and disconnected chips have a retry.
- "Add MCP server" dialog (new ui/mcp_servers.rs): a segmented Command/URL choice, rows for args, env and headers, inline validation, primary "Add" or "Add and attach". Escape returns focus to the `+` button.
- Settings → Connectors shows one "MCP servers" list (D13): the saved servers (edit, delete) and the agent's connectors (sign in, sign out) in one card, and the tab is always shown when MCP attachment is available. The list shows the URL's host, not the URL.
- Tools view (new ui/session_tools.rs): a sheet over the session with groups by source, one line per tool (name; the description in the row's tooltip, review of 6.7), a collapsed "Not available" section, error with retry. With D12 (follow-up change `turn-session-tools-off`), each offered or turned-off tool row carries a `kit::switch`; a turned-off tool stays in its group (switch off, muted name) and is not repeated under "Not available", which keeps `denied` and `shadowed` only. Reloads on `querymt/session/toolsChanged` (handled in `AgentsStore::on_incoming` next to `mcpAuthRequired`) while open. Not offered for sessions hosted on another node.
- store/mcp_notice.rs reads `kind`; `connect_failed` is described as "unavailable: <error>" without a sign-in action.

### D11. Secrets stay out of events and reported errors

- **Event.** `McpServerInfo` becomes `{ transport, name, command?, url?, env_names?, header_names? }`; `args`, `env` and `headers` are removed. `McpServerConfig::server_info` builds it and reduces the URL to scheme, host, port and path; a URL that does not parse is left out. This adds the workspace `url` dependency (already used by querymt-agent-runtime, no new features) to querymt-agent-core. `McpServerInfo` has no `deny_unknown_fields`, so a stored event with the old fields still deserializes and the old fields are ignored; stored rows are not rewritten. The shape change is **BREAKING** for typeshare consumers; nothing in this workspace reads the removed fields.
- **Error text.** `scrub_mcp_error(text, &McpServerConfig)` (agent/mcp.rs) replaces the server's URL with its reduced form, removes its query, fragment and credentials wherever they appear, and replaces each env value and header value of 8 characters or more, and each whitespace-separated part of a header value of that length, with `[redacted]`. It is applied where a client-supplied failure becomes a `SkippedMcpServer` and before the failure is logged. Shorter values are left alone: replacing `1` or `true` would destroy the message.

*Alternative:* keep the fields and blank the values. Consumers would read empty strings as real values, and the URL would still leak.

### D12. Turning tools and servers off and on: `querymt/session/setToolEnabled`

**Deferred.** Implemented by the follow-up change `turn-session-tools-off` (tasks 9.2 to 9.6 moved there); this change ships without `disabled` and without the switches. The decision below stands for it.

The review of 6.7 asked for a per-tool on/off switch in the tools view, for all tools, and the discussion of connectors (D13) for turning off a whole server the session's profile provides, since such a server cannot be detached. Agent side:

- `ToolConfig` (agent/core.rs) gains `disabled: ToolSet`, the session's turned-off tools, kept apart from `deny`. A whole server is the `server.*` selector `ToolSet` already has (`ServerTools::All`), so tools the server announces later stay off too. `SetDeniedTools` replaces the whole deny list and `deny` comes from the agent's configuration, so reusing it would drop configured denies and let a client turn on a tool the configuration denies.
- `tool_inventory` (D6) gives `disabled` after `denied`; a turned-off tool still claims its name, like a denied one, so turning a tool off never uncovers another source's tool of the same name. Server rows gain `disabled: bool` (the whole server is off).
- Skills: `is_mcp_server_visible` (agent/tools.rs) also checks `disabled`, so the skills of a turned-off server are hidden with its tools.
- A turned-off server keeps its connection (no reconnect when it is turned on again); disconnecting an agent-provided server for one session stays a non-goal.
- Storage: in the session store next to the session's other per-session settings, the way `querymt/session/setPinned` uses `set_session_pinned` (agent/handle/ext_session_ops.rs), loaded into the session actor's `ToolConfig` at materialize. Not a new durable `AgentEventKind`, for the reason given in D7 (older loaders could no longer read stored sessions).
- After a change the actor emits `ToolsChanged` (D7). The next model call reads the new `tool_config`, as `SetDeniedTools` already does (execution/tool_calls.rs). Read-only clients, remote-hosted sessions (`-32002`, as D6) and sessions not running are rejected.

**Decided (with the user): option A.** ACP has no notion of filtering a session's tools, so a client asks through a QueryMT extension method:

```json
{ "method": "querymt/session/setToolEnabled",
  "params": { "sessionId": "s", "tool": { "name": "search", "source": { "kind": "mcp", "server": "docs" } }, "enabled": false } }
{ "method": "querymt/session/setToolEnabled",
  "params": { "sessionId": "s", "server": "docs", "enabled": false } }
```

Exactly one of `tool` (name and the inventory's `source` shape) or `server` (an MCP server name); otherwise `-32602`. The answer is `{}`; clients read the inventory after `toolsChanged`. Registered in handle/ext.rs and `querymt_session_id_from_request`, listed in `get_capabilities` methods. It works with the v1 schema the runtime uses today (agent-core/src/protocol.rs re-exports `agent_client_protocol::v1::schema`); clients that do not know it are unaffected.

*Alternative (B, not now):* after the move to ACP v2, one custom config option `configId: "tools"` with `type: "_querymt/tools"` and the turned-off set as its value, through `session/set_config_option` and `config_option_update`. v2 lets clients ignore custom option types, so it is the ACP-native form; it is blocked on the v1 → v2 move of the ACP crates (a non-goal here). The stored set (selectors of `ToolSet`) is what B would report, so moving later needs no data migration; the method then stays as an alias or is retired.

*Rejected:* one v1 `boolean` config option per tool. It advertises hundreds of options that every ACP client (Zed included) shows, and `session/set_config_option` must reject a `configId` that is not advertised.

### D13. Connectors are MCP servers the client can attach

The review of 6.7 found that the agent's OAuth MCP servers ("connectors": `[[mcp]]` HTTP entries with `auth = oauth` in the agent configuration or a profile, signed in to through `_querymt/auth/*` with id `mcp:<server>`) cannot be attached to a running session: the desktop listed only its saved servers. The agent already supports it: a client-supplied HTTP server that asks for OAuth (`_meta.querymt.auth`) and matches a declared OAuth server by name and URL connects with the declared settings and the stored login (`McpConnectContext::resolve_oauth`), and as a client-supplied server it is skipped (not failed) without a login and retried by the next resume. Missing pieces:

- **URL in the auth status.** `AuthProviderStatus` gains `mcp_url: Option<String>` (`skip_serializing_if = "Option::is_none"`), filled for `mcp:<server>` entries with the declared URL (`OAuthService::mcp_auth_status`). An ACP HTTP server needs a URL, and `resolve_oauth` compares it. The URL is the one in the configuration the client's agent already uses; it goes to clients that may sign in to the server anyway. It is not put in events or logs.
- **Declarations of every profile.** The auth status and sign-in list the OAuth servers of the agent configuration and of every profile (`OAuthService::mcp_declarations`, `ProfileRuntimeHost::mcp_servers`), but `resolve_oauth` knew only the session's own configuration (`McpConnectContext::from_config(&config.mcp_servers)` in four places). So a connector of another profile, shown "Signed in", was rejected when attached. A shared `SharedOAuthServers` slot (`Arc<ArcSwap<Vec<McpServerConfig>>>`) goes into `AgentConfig`; the profile runtime manager shares it with every runtime it builds and fills it with the OAuth declarations of all profiles on every `mcp_servers()` call: once before it builds its first runtime (so a session can be resumed with another profile's connector before any client asked for the auth status), and on every auth status and sign-in. Later builds read no other profile. A profile that cannot be read keeps the declarations last read from it, and a catalog that cannot be listed keeps all of them, so one broken file does not take connectors away; and `McpConnectContext::for_agent(&AgentConfig)` uses the session configuration first and then the shared declarations. A name that the shared declarations declare with differing settings or URLs is not accepted from them (as `OAuthService::mcp_server` refuses a login for it). An agent without profiles has an empty slot and behaves as before.
- **Desktop: one list.** A connector is `rt.mcp_servers` entry with a URL. It is attachable under the id `connector:<name>` (saved server ids are `mcp-…`), in the same session lists, picker, chips and requests as saved servers (not in the `+` menu: review of 6.7): `build_servers` turns it into `{ "type": "http", "name", "url", "headers": [], "_meta": { "querymt": { "auth": { "type": "oauth" } } } }`. Saved servers and connectors are listed together by name. A connector the agent no longer lists is shown missing, like a deleted saved server. Settings → Connectors shows both in one "MCP servers" list.
- **Sign-in.** A connector attached without a login is skipped with `auth_required`; the existing notice offers "Sign in". After signing in, for a connector this app attached, the notice offers "Use in this session", which sends the session's list again (the resume retries skipped client servers), instead of "New session".
- **The session's own profile.** A connector the session's profile declares is already an agent-provided server of the session. Attaching it overrides that entry with the same declaration (one reconnect); detaching gives the agent's entry back, so it stays. The picker shows such a server (an inventory row with origin `agent`) as attached, marked "from profile", and choosing it sends nothing; turning it off is the server switch of D12 (group 9), in the tools sheet's group header (not in the `+` menu). On the start page there is no session yet: the auth status says which profiles declare each connector (`mcp_profiles`, and `mcp_agent_config` for the agent configuration), so the picker marks a connector of the launch profile (the agent's active profile when none is chosen, read from `active_profile_id` of `_querymt/profiles`) the same way; for an agent without profiles, one its configuration declares.

*Alternative:* OAuth for servers the user enters in the app. The agent would run OAuth against any URL a client sends and keep tokens for it; this changes the requirement "OAuth applies only to agent-configured servers" and is not needed for servers the profiles already declare. Not done.

### D14. Attached servers are not hidden by the agent's tool allow-list

The review of 6.7 (with the user): a profile with `tools = ["read_tool", "shell"]` has the policy `BuiltInOnly` (`infer_restricted_tool_policy`) and an allow-list without MCP selectors, so every tool and skill of a server the user attaches was left out as `denied`. Attaching was useless for such profiles. Decided (options B and D of the discussion):

- **Derived, not stored.** `ToolConfig` gains `attached: HashSet<String>` and `strict_mcp: bool` (default `false`). For every turn, tool inventory and `skill` tool, the session actor builds the effective config with `ToolConfig::with_attached(&runtime.mcp_servers)`: `attached` is the names of the runtime's client-supplied servers that are not also in its agent-provided (base) list, or empty when `strict_mcp` is set. The actor's own `tool_config` is not changed, so detaching a server needs no cleanup, a reload or another client's change is always right, and nothing new is persisted (the client owns the list, D1).
- **Rule.** `ToolConfig::allows` accepts an MCP tool of an `attached` server after the deny check (deny wins, and D12's `disabled` list is a separate check). `tool_inventory` offers MCP tools of an `attached` server although the policy is `BuiltInOnly`; `is_mcp_server_visible` lets skills of an `attached` server through after the deny check. Everything else is unchanged: the allow-list and policy still decide for agent-provided servers and for built-in and provider tools.
- **Overrides keep the profile's rules.** A client-supplied server with the name of an agent-provided one is not in `attached` (D13's "attach overrides the profile's entry" case). Otherwise attaching a same-named server would unlock tools the profile's `linear.read_issue` selector excludes.
- **Opt-out.** `[agent] strict_tools = true` (`AgentSettings.strict_tools`, `AgentBuilder::strict_tools`, `AgentConfigBuilder::with_strict_mcp_tools`) sets `strict_mcp`: client-supplied servers then follow the allow-list and policy and are left out as `denied`. For locked-down profiles (for example a read-only reviewer) that must not be widened by what a user attaches. Only the single-agent `[agent]` section gets the key; planner and delegate sessions are not changed (they inherit `false`, so they admit attached servers like the default agent).
- **Desktop (D option).** When the inventory shows an attached server as connected, lists tools of it as left out and offers none, the chip says "tools left out by the agent's settings" in the warning tone instead of the tool count. With D14 that only happens for `strict_tools`, a deny list or a policy that excludes provider tools; it keeps the chip honest in those cases.

*Alternative (A):* attached servers skip the allow-list in `allows` as a hidden rule. Same effect for the user; B (explicit set computed per turn) lets the inventory and the tests name the reason. *Alternative (C):* a profile opt-in only; does not help existing profiles. Rejected.

## Risks / Trade-offs

- [A slow client-supplied server holds the execution permit for up to 60 seconds, and prompts queue behind it] → The limit bounds it, `SessionQueued` tells clients, and the chip shows "connecting".
- [An idle unload (`unload_idle_in_runtime`) can remove the actor while a change is in progress, because the session looks idle] → Harmless: the change completes on a runtime nobody uses and its connections end with it; the next load or resume starts the session with that request's servers.
- [`RunningService::is_closed` may not notice a dead HTTP server] → The status reports what the agent knows; a failing tool call stays the signal. A stdio server that exited is detected, pinned by test.
- [Ending a stdio child on timeout relies on the transport ending it when dropped] → Pinned by the "Client-supplied server never answers" test.
- [A resume from one client removes servers another client attached] → Stated in the spec (one list per session); the desktop app shows such servers and asks before replacing them.
- [Stored `session_configured` events keep the values they were written with] → Non-goal; the CHANGELOG entry says so.
- [The error scrub leaves secret values shorter than 8 characters] → Transport errors do not echo env or header values in practice; the scrub is a second line and the URL is always reduced.
- [Secret values travel to the agent over the client connection] → Inherent in ACP; over WebSocket to a remote agent use `wss://`. Values never enter state files, logs, events or the inventory.
- [Windows Credential Manager limits the size of one entry (about 2.5 KB, not verified here)] → Saving reports the store's error and does not save. A task checks the limit on Windows and splits the entry per field if needed.
- [Linux keyutils does not survive a reboot] → The app shows "secrets unavailable" for the server and sends the others.
- [Moving the store selection out of querymt-utils could change Linux backend choice] → The code moves unchanged with its tests (`select`/`parse_preference`); querymt-utils re-exports the same behaviour. The Linux backends are not verified on macOS.
- [Keychain prompts on macOS for an unsigned dev build] → Reads are cached per app run; first-use prompt is expected.
- [The shared OAuth declarations (D13) can be older than the profile files] → They are read before the first runtime is built and refreshed whenever the auth status or a sign-in reads them, which is how a client learns a connector's URL in the first place. A profile edited after that is picked up by the next status read; one that cannot be read keeps what was read last. The first runtime build waits for one read of the catalog.
- [D14 widens what a locked-down profile can run: a user can attach a server with write tools to a read-only profile] → The deny list still applies, attaching needs a client with write access to the session, and `strict_tools = true` turns the behaviour off per profile. Tool calls of attached servers still go through the permission system like any other MCP tool.
- [Any client of the agent can attach a connector another profile declares, with the user's stored login] → Such a client can already sign in to it and start sessions of that profile; the URL and OAuth settings still come from the declaration.

## Migration Plan

- Agent: additive except three **BREAKING** points (duplicate names rejected; client connection failures skipped; `McpServerInfo` shape). Each gets a CHANGELOG "Unreleased" entry. No stored data changes and old events still load. Rollback is reverting the change.
- Desktop: the persisted state (`store::Persisted`) gains `mcp_servers` and `session_mcp` with `#[serde(default)]`, so existing files load with both empty. `Persisted` has no `deny_unknown_fields`, so an older app version loads a newer file, but drops the two fields when it saves. Keyring entries of a removed server are deleted with it; entries orphaned by a downgrade are harmless.
- Desktop against an older agent: the D8 flag is missing, so the MCP items and tools view are hidden.

## Open Questions

- Whether to skip failing agent-configured servers too (ACP v2 SHOULD). Deferred; does not change this change's specs or tasks.
- Whether to forward client-supplied HTTP servers to the owner of a remote session through a new mesh message. Deferred; D4 keeps the wire behaviour compatible either way.
- Decided: turning tools off goes through `querymt/session/setToolEnabled` (D12, option A).
