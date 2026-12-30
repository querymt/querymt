---
id: gpui-agent-connection
title: Agent connections, RPC routing and the store
description: How AgentsStore connects to an agent (transport, initialize, generations, reconnect), routes inbound JSON-RPC, handles permission and elicitation requests, and persists configs, prefs and saved MCP servers.
tags: store, connection, transport, rpc, websocket, acp, reconnect, generation, notifications, requests, permission, elicitation, prefs, persistence, state.json, mesh, bundled qmtcode
knowledge_paths: ["crates/querymt-gpui/src/store.rs", "crates/querymt-gpui/src/store/*.rs", "crates/querymt-gpui/src/transport.rs", "crates/querymt-gpui/src/local_agent.rs", "crates/querymt-gpui/src/rpc.rs", "crates/querymt-gpui/src/rpc_log.rs"]
knowledge_sources: ["crates/querymt-gpui/src/store/connection.rs#AgentsStore::connect", "crates/querymt-gpui/src/store/connection.rs#AgentsStore::on_incoming", "crates/querymt-gpui/src/store/connection.rs#AgentsStore::fail", "crates/querymt-gpui/src/transport.rs", "crates/querymt-gpui/src/rpc.rs"]
---

# Agent connections, RPC routing and the store

`AgentsStore` (struct in `src/store.rs`, methods in `src/store/*.rs`) is the app's one data entity. It owns `configs`
(`AgentConfig`: id, name, `Endpoint::{Process, WebSocket}`, `auto_start`, `host_managed`
for the web build's own server, which cannot be edited or deleted), `prefs`
(`Prefs`), one `AgentRuntime` per agent, the pending `requests`, and the weak index of open
sessions. Views observe it and re-render on `cx.notify()`. Feature areas that grew large live
in `src/store/*.rs` as `impl AgentsStore` blocks or helpers (automations, delegates, fork,
launch, worktree, pins, plans, plugins, mesh, setup, sidebar order, and MCP servers: `mcp`
holds the saved servers and attachments, `mcp_live` the attach flows and tool inventories of
open sessions; see [mcp-servers.md](mcp-servers.md)).

### Sub-states and accessors

`AgentsStore` keeps its state in plain structs whose operations never take a `Context`,
spawn a task or send RPC (design D7 of `restructure-gpui-large-modules`):

- `Requests` (`store/requests.rs`) holds the permission and question cards. `receive`,
  `resolve`, `retire`, `reconcile`, `on_notification` and `set_draft` return what the store
  has to do next (answer the agent, notify); the `AgentsStore` methods do it.
- `Prefs` has its setters (`record_pick`, `add_workspace`, `set_launch_mode`, ...); the store
  methods call them, then `save()` and `cx.notify()`.
- `DelegateReferences` (`store/references.rs`) holds the lookup queue, the answers and the
  glance cache with its revisions (`wants`, `apply_lookup`, `begin_glance`,
  `finish_glance`, `invalidate_glance`).
- `OpenSessions` (`store/hub.rs`) is the weak index of open sessions (`get`, `live`, `all`,
  `insert`). It holds GPUI handles, so its tests use `TestAppContext`; the others have plain
  `#[test]`s.

`AgentRuntime` groups its fields by owner (D8): `connection` (`Connection`: state, `rpc`,
tasks, generation, capabilities, log, wire, process), `catalog` (`Catalog`: the sessions and
their load state), `models_state` (`ModelsState`), `mesh_state` (`MeshState`) and
`auth_state` (`AuthState`), beside the few fields that stay on it (`schedules`,
`action_error`, `pending`, ...). Views read them directly (`rt.catalog.sessions`). A field is
`pub` only when something outside `store` reads it, and `rpc` is store-private, so the UI
cannot send through a shared `&AgentRuntime`. Capability questions go through the methods
(`supports_method`, `feature`, `can_pin`, ...).

`AgentsStore.prefs`, `configs`, `launch` and `requests` are private (D9): read them with
`prefs()`, `configs()`, `launch_state()` (not `launch()`, which starts a session) and
`requests()`, and change them with the setters (`update_prefs`, `set_*`, `add_config`, ...),
which save and notify. Tests and the film harness may use the `#[cfg(test)]` `prefs_mut()`
and `configs_mut()`.

## Connecting

`AgentsStore::connect` is one async task: `transport::connect(target)` →
`RpcClient::new(outgoing)` → a reader task → `initialize` → `load_details` (capabilities,
models, session catalog, profiles, providers, mesh). A local process agent (not a WebSocket
one, which has no process of ours) is not started in two cases, and `connect` then sets
`action_error` and a warning in the agent's log and returns: while an update is being
installed (`installing()`: "An update is being installed; the agent starts again when it is
done.", because the install replaces the agent's files), and while its previous process was
stopped (`stop_process`) but has not exited yet (`AgentsStore::exiting`, `still_exiting`:
"The previous process has not exited yet; try again in a moment."), so two processes never
share one agent's mesh identity. Where the caller knows the old process is on its way out
(`reset_with_seeds` for the `auto_start` agents), `connect_after_exit` is used instead: the
agent shows as connecting, waits for the exits (`updates::wait_exits`, `STOP_TIMEOUT`), then
calls `connect`, or `fail`s with "The previous process did not exit in time.". It bumps the
generation, so any connect or disconnect in between makes it moot.

- **Transport** (`src/transport.rs`): every backend returns the same `Connection { outgoing:
  Sender<String>, incoming: Receiver<Inbound>, pid, exit }`. `Inbound` is `Message` (a JSON-RPC
  line), `Parsed` (the same, already parsed on the native transport's thread, so a large
  catalog page or history window is not parsed on the UI thread; `RpcClient::handle_parsed`),
  `Log` (agent stderr), `Note` (transport notes) or `Closed(reason)`. `exit`
  (`Exit`, `None` for a WebSocket) is marked once a local process has exited and been reaped;
  `has_exited` and `wait(timeout)` read it. Closing the outgoing sender tears the transport
  down (a local process is then killed and reaped). The native `incoming` queue is bounded
  (`INBOUND_CAPACITY`, 1024): when the UI falls behind, the reader threads wait
  (`send_blocking`), which slows the peer down instead of letting the queue grow. The native
  WebSocket accepts a frame as large as a message (64 MiB): the agent sends each message as one
  frame, and a tool's original image can exceed tungstenite's 16 MiB frame default. In test builds `transport::connect` asks
  `transport::fake` first: a connector installed on the thread (`fake::install`, used by the
  film harness) can hand back a scripted `Connection` instead of starting a process; `None`
  falls through to the real transport.
  Local processes are native only and are tied to the app's lifetime through
  `src/agent_lifetime.rs` (see [updates.md](updates.md)); the browser can only open
  WebSockets. `Target::Command { command_line, telemetry }`: a local process is
  started with `QMT_NO_TELEMETRY=1` unless usage data is on (`agent_command`); the variable is
  never set to turn reporting on, and an inherited one is left alone. The runtime remembers
  what each process was started with (`AgentRuntime.connection.started_telemetry`), see
  [updates.md](updates.md#usage-data).
- **RPC** (`src/rpc.rs`): `RpcClient::request` returns a future for the response;
  `handle(text)` matches responses to pending requests and returns `Incoming::{Request,
  Notification}` for everything else (`handle_parsed` does the same for a message the
  transport already parsed); `fail_all` fails pending requests when the transport
  closes. Dropping a request future removes its pending entry. Incoming lookup responses
  carrying a turn excerpt are excluded from wire recording and debug printing.
- **`initialize` capabilities** matter for what the agent sends: `plan`, `subagents`,
  `session.compaction`, `session.notices` (why a run stopped on a limit, see
  [sessions.md](sessions.md)), `elicitation.form` and `_meta.querymt.sessionLoadSnapshot.epoch`
  (the transcript is built from the `session/load` snapshot, so the agent skips replaying
  history as `session/update`s). The session reducer is tested against exactly these shapes.
- **What the agent offers back** is read from its capabilities: `features.*` through
  `AgentRuntime::feature` (for example `session_mcp_replace`, which gates every MCP
  attachment, `can_replace_session_mcp`) and the method list through `supports_method` (for
  example `querymt/session/tools`). Older agents leave them out and the UI hides what
  depends on them.

## Generations

Each `connect`/`disconnect` bumps `AgentRuntime.connection.generation` and clears `pending` (the action
tags in flight belong to the old connection), the transcript reference cache and the title
observation order. Async continuations use `live(id, generation)` and do nothing when it
no longer matches, so a late response from an old connection can never touch the new one.
Closing the old `RpcClient` fails its pending requests, so those continuations do run,
with `Err("Disconnected.")`:
the generation check is what keeps them out. Do the same in any new async store code
(test: `ext_answer_from_an_old_connection_is_ignored`).

`titles::read_catalog` tracks the connection's title observation counter around root,
child and pinned catalog reads. It retries if the counter changes during a read rather
than applying a potentially stale result. The store does not keep a second title cache.

## Failure and reconnect

`fail` closes the RPC client, marks `ConnState::Failed`, retires requests, rebinds open
sessions to the dead link and calls `schedule_reconnect`. Only WebSocket agents with
`auto_start` reconnect, backing off 250 ms doubling to 8 s (`reconnect_delay`, like the web
client). After a successful reconnect, `rebind_sessions(id, reload = true)` reloads every
open session, because their live updates were lost with the old connection, and continues
any MCP server change whose answer was lost with it (`continue_mcp_agent`). The first
`initialize` after a mesh switch restart counts as a reconnect too (`mesh_restart_done`
returns whether there was a switch), so the sessions cut off by the restart are reloaded.
So does the first `initialize` after an install stopped the agent (`take_install_reload`,
see [updates.md](updates.md)): it carries no restart record, so the store keeps its own
mark, which a disconnect does not clear.

## Inbound routing (`on_incoming`)

- **Requests** from the agent (`session/request_permission`, elicitations) are parsed by
  `parse_request` into a `PendingRequest` card; anything unknown is answered `-32601`.
  `receive_request` dedupes re-deliveries by key: a re-delivered permission supersedes the
  old RPC id, a rejected answer re-opens the card keeping its draft. On disconnect,
  `retire_requests` leaves cards with a stable identity `offline` (waiting for re-delivery)
  and resolves the rest as "No longer pending". Cards render in the Inbox and inline in the
  session (`src/ui/inbox.rs`). An elicitation card's Copy button puts
  `store::request_help::request_text(&req)` on the clipboard: the request as plain text
  (title, detail, each field with what it takes and its options); permissions have no Copy
  question button.
  - **Approval arguments** come directly from `toolCall.rawInput`. A nonempty command
    string alone stays as written. With an all-string `args` array, the card formats the program
    and each argument as a shell word through `ToolCall::command()`; with other fields it
    is labelled `command:` and those fields also appear. Malformed `args` are shown as
    fields rather than dropping entries. Other multi-field objects show each `key: value`
    on its own line, with strings unescaped and non-strings as JSON. A lone familiar field
    (for example `path` or `query`) shows just its value if it is a nonempty string.
    A string-valued `script` is shown as `script: <text>`, not JSON, even on one line;
    any other lone multiline string not covered above also keeps its key and line breaks.
    Remaining lone fields use JSON.
    A nonempty bare string is shown as written; other non-object values use JSON. An empty
    object shows no argument block. Missing or null input falls back to all available
    `locations[].path` values, one per line. `accept_delegation_result` with a parsed
    `AcceptAsk` instead shows the merge review (see [ui.md](ui.md#sessionpane-one-session-surface-two-densities)).
- **Session notifications** are addressed with `SessionKey::from_update(agent, params)`. A
  live `OpenSession` queues its inputs (`session/update`, `stateUpdate`, `runtimeChanged`,
  `inputState`) and schedules its own flush. Updates for a session no surface holds change
  no transcript; `session/update`s arriving before a launched view exists are kept as early
  slash commands (`src/store/early_commands.rs`). Session changes can also invalidate a
  cached glance (`invalidate_reference_glance`) even if no pane has that session open.
- **Title patches** from the current connection (`session_info_update` with a string or
  null `title`) go through `project_title_notification`. It patches existing catalog rows
  even without an open pane, invalidates the cached glance and queues the patch on the
  open session if there is one. Quick open reads the catalog, so it sees the committed
  title too. An omitted title follows normal routing without changing the title; explicit
  null clears it.
- **Other list-level notifications** (runtime/lifecycle/update) schedule a debounced
  `session/list` refresh of the first page of root sessions and of forks (1.2 s), so the
  sidebar phase stays current.
  Streamed `session/update`s (message, thought and user chunks, `tool_call_update`,
  `usage_update`, `plan`, `available_commands_update`; `is_streamed_update`) do not: they
  change nothing the list shows, and re-reading on each chunk kept a `session/list` going
  every 1.2 s for as long as anything streamed;
  pins, plans, mesh membership, MCP auth (`querymt/session/mcpAuthRequired`), tool
  inventory hints (`querymt/session/toolsChanged`), plugin updates, schedules, delegate
  models, model catalog changes and recipe download progress
  (`querymt/recipes/downloadProgress`, `on_recipe_progress` in `src/store/recipes.rs`) each
  have their own handler in `src/store/*.rs`. Recipe downloads belong to the connection that
  reported them: `connect` and `disconnect` reset the runtime's `RecipeState`.
- QueryMT extension methods are matched tolerant of a leading `_` (`_querymt/...` and
  `querymt/...`, via `trim_start_matches('_')` or `ends_with`); `session/update` and
  `elicitation/complete` are matched exactly.

## Extension calls

`AgentsStore::ext(id, tag, method, params, cx, then)` is the helper for one-off agent
methods: it marks `tag` pending on the runtime (`is_pending`) and sends the request. When the
answer arrives on the same generation it clears the tag, records an error in
`action_error` and runs `then`; after a connect or disconnect it does nothing (the tag was
already cleared, and the same action may be pending again on the new connection).

`AgentsStore::change_title` (`src/store/titles.rs`) uses one `SessionKey` (agent and
session) for save and reset. It uses `offers_title_edit` to recheck local eligibility and
advertisement of `querymt/session/setTitle`, then sends `_querymt/session/setTitle` with a
title string or explicit null to reset. It projects the committed `title` and `updatedAt`
from a successful reply through the same path as a live patch, never the draft. It ignores
replies from old connections. If a newer title was observed for that session while the
request was pending, including an explicit clear, it schedules a catalog refresh instead
of applying the reply over that observation.

Transcript references use the advertised `querymt/session/lookup` separately from action
pending state. Unknown IDs are batched on the transcript's owning connection for metadata
only. The hover fetch requests one target with `includeLastTurn`, checks the returned owner,
and uses a 30-second in-memory cache for local glances; it never caches remote excerpts
across hovers.

## Persistence

`Persisted { configs, prefs, mcp_servers, session_mcp }` is saved as JSON to
`<config_dir>/querymt-gpui/state.json` natively and to `localStorage["querymt-gpui:state"]`
on the web. Natively `AgentsStore::save` only queues the state: a writer thread
(`persist::writer`) serializes and writes it, merging saves queued meanwhile (the newest
wins) and skipping a state the file already holds. `flush_saves` waits for the writes, and
the app calls it as it quits (`on_app_quit`), before a failed start exits, before the
new version starts on a restart to update, and when a saved MCP server is reported saved.
Sets of agent-chosen ids (`merge_sessions`, the older catalog page in `DetailsLoad`) use the
standard randomized `HashSet`, not `util::FastSet`, which is for keys the app makes itself. New fields (in `Persisted` and in `Prefs`) must use `#[serde(default)]` so older
files still load (tests: `old_prefs_load_with_quick_defaults`). `mcp_servers` holds saved MCP
servers without any secret value, and `session_mcp` the server ids attached to each session;
secrets are in the OS credential store ([mcp-servers.md](mcp-servers.md)).
`reset_app_data` ("Reset app data" in Settings) also deletes the saved servers and their
secrets (`forget_mcp_servers`) and sets the usage data choice back to not asked.
`Prefs::telemetry` is the one field whose missing value is not its serde default: on load
(`startup_state`), a saved state without it becomes `Some(true)` while a fresh install stays
`None` (`usage_data::after_load`; [updates.md](updates.md#usage-data)).
First-run seeds (`seed_configs`): `--agent host:port` / `QMT_AGENT` adds a WebSocket agent;
`qmtcode` on `PATH` adds "Local qmtcode" (`qmtcode --acp`); on the web, the serving origin's
`/acp/ws` or `?agent=`. A seed is skipped when a saved agent has the same id or the same
endpoint; local command lines are compared without `--mesh` (`same_endpoint`), so turning
mesh on never seeds a second local agent.

## The mesh switch of the bundled agent

`qmtcode` only reports `features.mesh` while it runs with `--mesh`, so the Mesh page's
"Turn mesh on" / "Turn mesh off" is the command line: `store/mesh_toggle.rs` rewrites it
and restarts the agent (`stop_process`, wait for the child to exit so the new one takes
over its mesh identity and `~/.qmt/mesh_state.json`, then `connect`). `stop_process` keeps
the child's exit handle in the store (`AgentsStore::exiting`) until it has exited: `connect`
refuses to start the agent while its old process runs, and `stop_local_agents` (updates)
waits on those handles too. If the old process does not exit within `STOP_TIMEOUT` the
command line is still rewritten, nothing is started, and the page shows the failure with
"Try again". While an update is being installed no switch starts at all (`action_error`:
"An update is being installed; mesh can be switched when it is done."). The continuation
after the wait only runs while the agent's connection generation and the recorded switch are
still the ones it started with (a disconnect, reset, newer switch or a plain `connect`
cancels it); a cancelled switch drops its own restart record (one with the same agent,
generation and `stopping`; a newer switch's record is left alone) so no spinner is left
behind; only one switch runs at a time. The restarted agent reloads
its open sessions like after a dropped connection. It is offered for
the **bundled** copy only (`local_agent::bundled_available`: the copy shipped with the app
is the one known to be built with the `remote` feature) and only for the plain form the
app itself writes, `qmtcode --acp [--mesh]` with no quoting, no `--` and no value after
`--mesh` (`local_agent::mesh_state`). A command line of the user's own (`--mesh=addr`,
`--mesh-join`, `--mesh-peer`, `--acp-ws`, a WebSocket agent) is never rewritten; the page
says to change it on the Agents page. While the agent is restarting, the page belongs to
the switch (`AgentsStore::mesh_restart`): a spinner, then, if the agent cannot start
again, its failure with "Start without mesh", "Try again" and "Dismiss". The switch is
over once the agent initializes (`mesh_restart_done` in `connect`). Open sessions of that
agent lose their live connection, so the page confirms the restart first
(`open_session_count`, `ui/mesh.rs` → the dialog in `ui/agents.rs`). Native only: the
browser starts no processes.

## Joining and leaving a mesh

`store/mesh_join.rs` owns the join flow of the Mesh page, the palette and `qmt://` links
(OpenSpec change `redesign-gpui-mesh-page`). `AgentsStore::join: Option<JoinFlow>` is the
whole state; the Join dialog (`ui/mesh_join.rs`) only projects it, so the flow survives the
agent restart and page changes. `JoinFlow { agent, text, preview, stage, pending_link,
restarted }`; `JoinStage::{Editing, ConfirmRestart { sessions }, Restarting, Connecting,
Joined(Joined), Failed(JoinFailure)}`; `Preview::{Idle, Checking, Ready(InvitePreview),
Rejected, Blind}`; `JoinFailure::{InviterUnreachable, InviteInvalid, InviteExpired,
MeshNotRunning, TimedOut, Other(message)}`.

- `open_join(link)` opens the flow on the primary agent. A link that arrives while another
  is edited or joined is held as `pending_link` (`use_pending_link` / `keep_current_link`
  choose); one that arrives while `pending_link` is already set waits in `waiting_links`, and
  `offer_waiting_links` hands those over one at a time once the dialog can hold one. Nothing is
  joined without `start_join`.
- `set_join_text` (typing) checks `looks_like_invite` first (`qmt://mesh/join/…` or a bare
  token of 40+ URL-safe characters), then waits `INSPECT_DEBOUNCE` (300 ms) and calls
  `_querymt/mesh/inspectInvite` `{ invite }`. A link handed over whole (clipboard, `qmt://`)
  is checked at once. Each check carries a request number (`JoinFlow::inspect`); a late answer
  to an earlier check is dropped, even when the same text was typed again. The answer fields are `mesh_name`, `inviter_peer_id`, `expires_at`,
  `expired`, `already_joined`. **Older agent**: when `querymt/mesh/inspectInvite` is not in
  `supports_method`, an invite-shaped link is `Preview::Blind` and joins without details.
- `start_join`: mesh on sends `_querymt/mesh/join` `{ invite }` (stage `Connecting`). One task
  kept in the flow races the answer against the 45 s `JOIN_TIMEOUT` (→ `TimedOut`); the loser is
  dropped, so a timed-out or closed join stops waiting. The agent runs each join to its end,
  one per mesh at a time, so `Try again` while the first is still admitted waits for it and answers
  `already_joined`. Mesh off on the bundled agent goes through `set_mesh_enabled(.., true)`
  (design D2): `ConfirmRestart` when sessions are open, then `Restarting` once the switch has
  accepted (a refused switch fails with its reason). `join_after_connect`, called from
  `load_details` right after the capabilities are read, sends the join once the agent is back
  with `features.mesh`, and fails when the capabilities could not be read. A disconnect of the
  agent ends a waiting join (`join_agent_stopped`); `Try again` after a restart that failed
  waits for the old process (`connect_after_exit`). A custom command line fails with a message
  instead.
- Failures are read from the error's `data.reason` (`inviter_unreachable`,
  `invite_revoked`/`invite_consumed`, `invite_expired`, `mesh_not_running`, `other`) with
  `JoinFailure::from_error`; an **older agent** that sends only a message is classified by
  its words (`classify`). `InviteInvalid` and `InviteExpired` are not retryable: `can_join`
  is false after them until another link is entered. `Other` shows the agent's `data.error`
  when the error has one, else the error's JSON-RPC `message`, else the error's own text
  (`JoinFailure::from_error`).
- Expiry: `InvitePreview::expired_at(now)` adds the preview's `expires_at` (seconds; `0` is no
  deadline) to the agent's `expired`. `can_join`, `send_join` (every way to the request), the
  restart confirmation and the restart after a failed one all check it, so an invite that ran
  out while the dialog waited fails as `InviteExpired` instead of being sent.
- On success the flow re-reads the mesh through `on_mesh_membership_changed`, the debounced
  re-read the agent's `querymt/mesh/joined` starts too (`mesh_live.rs`), so the Machines list
  fills without a manual refresh. A joined mesh is named by the scope's `name` (the invite's
  mesh name, saved by the agent), else by the machine that invited (`mesh_name`; the scope's
  id is `<its peer id>:<mesh name>`). "unknown", which the agent sends for a machine that could
  not read its own name, is no name (`util::known_name`, also in `peer_name`).
- **Leave**: `joined_meshes(agent)` lists the `iroh` scopes of `MeshStatus::scopes`
  (`querymt/mesh/status` `scopes: [{ kind, id, role? }]`) whose `role` is `member`; a
  mesh this agent hosts (`host`, `both`: creating an invite makes one) cannot be left and
  is not listed. An agent that sends no `role` gets every `iroh` scope. `can_leave_mesh` is true only when
  `querymt/mesh/leave` is advertised (an **older agent** gets no `Leave mesh`).
  `leave_mesh(agent, mesh_id, forget)` sends `_querymt/mesh/leave` `{ mesh_id }`; on success it
  re-reads through `on_mesh_membership_changed`, the same debounced re-read as the agent's
  `querymt/mesh/left` and the disconnected peers' `peerExpired`, so one leave is one refresh.
  Its pending mark (`mesh_refresh_scheduled`, like `pins_refresh_scheduled`) holds the
  connection generation it was set for: a reconnect drops the debounce task, and a mark of an
  older generation does not hold the next refresh back. A
  failure goes to `action_error` and the mesh stays. When the agent advertises
  `features.mesh_leave_forget` (`can_forget_on_leave`), the confirmation offers "Forget sharing for
  machines only in this mesh"; ticked, the request adds `forget_peers: true` and the reply's
  `forgotten_peers` leave `managed_peers` and `sharing` at once, so they get no offline row. Without
  it, a peer with saved sharing stays listed as offline after the leave (`mesh_access::peer_ids`).
  Peers in `failed_peers` could not be forgotten: they stay listed (the text says "offline")
  and `action_error` says so. The agent never forgets a peer it has reached over the LAN
  (`MeshStateStore::is_lan_peer`), so such a peer's sharing stays whatever the choice. The app
  keeps no retry state and offers no retry: the agent saved the intent with the
  leave and retries it itself when it starts (a rejoin cancels it). The confirmation's text
  follows the forget choice. `unconfirmed: true` means the agent's runtime had
  not dropped the connections yet; it is logged, and the peers go as they expire.
- **Invites**: `create_invite_here` sends `{ ttl, max_uses: 1, mesh_name: <hostname> }`.
  Its failure is `AgentRuntime.mesh_state.invite_error` (the Invite dialog), not `action_error` (the
  page banner). `invite_links` keeps the link of each invite created in this app session
  so a pending row can show it again (`show_invite_link`).

Tests use `rpc_for_test` (the fake connector: requests arrive on a channel, answers go
through `RpcClient::handle`) and `cx.executor().advance_clock` as the controllable clock.

## Files

| File | Purpose |
|------|---------|
| `../src/store/types/agent.rs` | `AgentConfig`, `Endpoint`, `normalize_address`, `same_endpoint`. Re-exported by `store.rs`, as are the other `types` modules. |
| `../src/store/types/model.rs` | `Model`, `model_key`, `find_model`, `find_model_exact`. |
| `../src/store/types/session.rs` | `SessionSummary` (`not_attached`: a session of a node that answers, without an attachment here, by `connectionState` and the observation's `reason`; the load that opens it, or a `runtimeChanged`, clears it, other unknown statuses stay "Status unavailable"), `Worktree`, `RemoteOwner`, `Attachment`. |
| `../src/store/types/mesh.rs` | `MeshStatus`, `MeshScope`, `MeshNode`, `MeshInvite`. |
| `../src/store/types/provider.rs` | `ProviderAuth`, `Profile`, `parse_auth_status`, `parse_profiles`, `parse_provider_errors`. |
| `../src/store/requests.rs` | Pending permission and elicitation requests: `PendingRequest`, the form types, `parse_request`, `approval_arguments` (full request input or locations, not the transcript preview; string scripts use `script: <text>`, not JSON), the permission's tool call ID and optional merge review, `elicitation_content`, the stepped question card's rules (`stepped`, `step_states`, `first_incomplete`, `actions_at`: Back, Next or Submit, Decline), the elicitation recovery helpers, and the `AgentsStore` request methods (`receive_request`, `resolve_request`, `answer_permission`, `answer_elicitation`). |
| `../src/store/runtime.rs` | `AgentRuntime` (one per agent) with its groups `Connection`, `Catalog`, `ModelsState`, `MeshState` and `AuthState`, `OAuthFlow`, `ChildList`, `ConnState`, and the per-agent capability checks. |
| `../src/store/prefs.rs` | `Prefs` and the types in it (`QuickPrefs`, `SendPrefs`, `DiffLayout`, `PickerLayout`, `SendShortcut`, `ImageSendMode`, `AppearanceVersion`), and the preference setters on `AgentsStore`. |
| `../src/store/persist.rs` | `Persisted`, state file load and save, config seeding (`seed_configs`, `local_qmtcode_seed`, `startup_state`), `reset_app_data`, and the `seed_tests`. |
| `../src/store/connection.rs` | Connection lifecycle: `connect`, `stop_process`, `disconnect`, `refresh*`, `fail`, `schedule_reconnect`, `on_incoming`, `load_details` (one `DetailsLoad` method per phase: capabilities, models, first catalog page, rest of the catalog, finish), `load_extras`. |
| `../src/store/models.rs` | Model loading (`ModelsRead`, `ModelsAnswer`, `fetch_models`, `refresh_models`, `load_models`) and picks (`mode_pick`, `launch_model`, `recent_models`, `note_pick`, `follow_mode`). |
| `../src/store/catalog.rs` | The session catalog: `machine_name` (the one name of the machine a session runs on), `set_pinned`, `delete_session`, `load_children`, `set_lifecycle`, `merge_sessions`, `fetch_session_page(s)`, `schedule_sessions_refresh`. `Catalog.sessions` holds the root sessions and, for the sidebar, the open forks and worktree sessions (`open_forks_scope`) and everything pinned: `DetailsLoad::forks` reads them at a start with one list each (one per mesh peer shown), never one per parent, and the refresh reads the latest page of forks. Readers choose with `SessionSummary::root` (the Sessions page, which loads children per parent) or `users_own` (roots, forks and worktree sessions, not delegates). |
| `../src/store/references.rs` | `DelegateReferences`, `session_reference`, `reference_on`, `discover_delegate_references`, the reference glance cache; `look_up_folder` (the folder of an open session nobody named). |
| `../src/store/hub.rs` | `OpenSessions`, `live_session`, `with_session`, `adopt`, `open`, `on_session_event`, `send_prompt`, `set_session_option`, undo and redo of workspace changes. |
| `../src/store/invites.rs` | Mesh invites: create, show, revoke, dismiss. |
| `../src/store/auth.rs` | Provider API keys, auth method, logout and OAuth. |
| `../src/store/wire.rs` | Wire helpers: `config_options`, `update_options`, `apply_option_value`, `find_option`, `percent_encode`, `load_error_report`, `json_size`, `prompt_content`, `strs`, `str_at`. |
| `../src/store/test_support.rs` | Test helpers shared by several modules' tests (`next_request`). Each split module keeps its tests in a child file, `store/<module>/tests.rs` (`requests`, `connection`, `models`, `references`, `hub`, `prefs`, `launch`, `wire`, `invites`, `runtime`, `types/provider`, `types/session`). |
| `../src/store/launch.rs` | Where a new session runs: local or mesh peer, checkout or new worktree, peer profiles. A peer that clearly shares no sessions (`Incoming::denies_sessions`; an unknown answer is not a no) is a `denied` target, listed last. A chosen one stays chosen: `launch_target_denied` (its sharing, or `mesh_access_denied` to the profile request) says why and blocks the start, until a new sharing answer allows it. |
| `../src/store/early_commands.rs` | Slash commands advertised before a launched session's view exists. |
| `../src/store/delegates.rs` | Delegate model routing of a session's profile, read after each load and once after a launch (`refresh_delegates`), since a new session is shown without a load. Also the choices for the next session on this machine, one `DelegateState` per agent and actual profile under a key no session has (`next_session`): a profile's choices never show for another one with the same roles, are there again at once when it is chosen again, and a late answer to `querymt/profile/agents` changes its own profile only. They are in memory only. `route_new_session` applies them between `session/new` and the first prompt: it reads the session's routes, refuses a choice whose profile or delegate is another now, sets what differs, and clears what an earlier try had set. |
| `../src/store/fork.rs` | `session/fork` from a reply or the last turn. |
| `../src/store/worktree.rs` | Worktree session creation and handoff. |
| `../src/store/automations.rs` | ACP schedule catalog and mutations. A peer's automations need its session permission: one that clearly shares no sessions (`denies_sessions`) is not asked and its old ones go; a `mesh_access_denied` answer is no error (`refused`), and a new sharing answer asks again. Other failures name the machine (`list_failure`). |
| `../src/store/sidebar.rs` | Stable, user-ordered open/pinned session lists (`users_own` sessions) and attention markers. A settled agent's missing sessions lose their place, so `catalog_loading` ends only after the forks are read. |
| `../src/store/plans.rs` | Plans (todo lists) of listed sessions without opening them. |
| `../src/store/pins.rs` | Live pin changes from other clients (debounced per connection generation); `pinned_scope` lists every pinned session, forks too. |
| `../src/store/mesh_live.rs` | Mesh joined/left/peer-expired handling: one debounced re-read per connection generation. |
| `../src/store/mesh_join.rs` | The `JoinFlow` state machine (preview, restart, join, failures), `leave_mesh` and the joined-mesh list. |
| `../src/store/mesh_toggle.rs` | The Mesh page's mesh switch of the bundled agent: `--mesh` in the command line, and the restart it needs. |
| `../src/store/mcp_notice.rs` | MCP servers a session had to skip, with the agent's `kind` (sign-in missing, connect failed, remote session). |
| `../src/store/mcp_servers.rs` | The user's saved MCP servers, the agent's connectors, the servers attached to each session, and the `McpSnapshot` an open session builds its `mcpServers` from. See [mcp-servers.md](mcp-servers.md). |
| `../src/store/mcp_secrets.rs` | Secrets of saved MCP servers in the OS credential store (design D9 of `attach-session-mcp-servers`). |
| `../src/store/mcp_session.rs` | Attaching MCP servers to an open session through `session/resume`: the pending / held / sending / reconciling machine, the inventory gate and the per-server states (`mcp_chips`) shown by the composer's MCP servers button and the servers dialog. |
| `../src/store/mcp_tools.rs` | A session's tool inventory (`querymt/session/tools`) and the `toolsChanged` hint; a read's answer resumes a waiting change. |
| `../src/store/plugins.rs` | Provider plugin update progress. |
| `../src/store/model_sources.rs` | Where the model picker lists a model: `Source`, `model_source`, `models_by_source`, `sort_for_sources`; see the model picker part of [ui.md](ui.md). |
| `../src/store/recipe_settings.rs` | What a recipe and its variants set, read once (`load_recipe_settings`), and whether the effort is used (`effort_unused`). |
| `../src/store/recipes.rs` | Model recipes (`querymt/recipes/*`): the per-agent `RecipeState` (downloads, the pending pick, notices), `downloadProgress` handling and trust; see the model picker part of [ui.md](ui.md). |
| `../src/store/setup.rs` | First-run readiness and onboarding state; `finish_onboarding` gives an unmade usage data choice the default (on). |
| `../src/store/agent_log.rs` | Per-agent log: app notes plus parsed agent stderr. |
| `../src/store/devtools.rs` | Developer mode toggle and wire recording. |

Related: [sessions.md](sessions.md) for what an open session does with the inputs routed to it,
[mcp-servers.md](mcp-servers.md) for MCP servers.
