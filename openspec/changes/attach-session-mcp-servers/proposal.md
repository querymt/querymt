# Proposal

## Why

MCP servers can only be given to a session when it is created or reopened, and QueryMT Desktop never sends any: every `session/new`, `session/load` and fork carries `"mcpServers": []`. A user who wants a tool from an extra MCP server in the middle of a conversation has to start a new session. ACP already has the right request for this: `session/resume` carries `mcpServers`, and ACP v2 states that resuming an active session replaces the client-provided servers. QueryMT ignores the list when the session is already running.

Users also cannot see which tools the agent actually has. Tool policy, allow and deny lists, name collisions and skipped servers all change the set, and today it is only visible in the `tools_available` event, which desktop clients do not receive. Attaching servers makes that question more pressing, so this change shows the effective tool set in the desktop app too.

## What Changes

**Agent (ACP)**

- **`session/resume` on a running session applies a changed `mcpServers` list in place.** When the session is idle, the agent validates the new list, connects the servers that were added or changed, disconnects the ones that were dropped and answers like a normal resume. Servers that did not change keep their connection, and the session keeps running: its actor, its "allow for this session" approvals and its agent-configured servers are untouched. The next turn sees the new tools.
- Only the client-supplied servers are replaced. Servers from the agent configuration, `.agents/mcp.json` and runtime attachments are kept. A client-supplied server that overrides an agent-configured server of the same name gives it back when it is removed.
- A resume that changes servers while a turn is running is rejected with an error that says so. A prompt sent while a change is being applied waits for it. `session/load` never changes the servers of a running session.
- The client-supplied list belongs to the session, not to one client: a resume from any client replaces it for all of them.
- A resume retries client-supplied servers that are currently skipped or whose connection ended, so sending the same list again is the way to retry.
- Duplicate server names in `mcpServers` are rejected with `-32602` on `session/new`, `session/load` and `session/resume`. **BREAKING** for clients that send duplicates today (the last one silently won).
- **A client-supplied server that fails to connect is skipped and reported** instead of failing session setup, matching ACP v2 ("continue without that server and tell the user"). A client-supplied server that does not finish connecting within 60 seconds counts as failed. It is reported through `_meta.querymt.skippedMcpServers` and the `querymt/session/mcpAuthRequired` notification with a new `kind` field (`auth_required`, `auth_unavailable`, `connect_failed`, `unsupported_remote`). Failures of agent-configured servers keep failing session setup. **BREAKING** behaviour change for client-supplied servers.
- The `session/resume` response reports the session's skipped servers in `_meta.querymt.skippedMcpServers`, like new and load.
- Resume of a session hosted on another mesh node still succeeds and still does not apply `mcpServers`; each requested server is now reported as skipped with kind `unsupported_remote`. The feature is local-session only for now.
- **The `session_configured` event no longer carries secrets.** For every MCP server it lists environment variable names and header names instead of their values, drops stdio arguments, and reduces the URL to scheme, host and path. **BREAKING** for consumers of that event.
- Connection error text of client-supplied servers is reported and logged without the server's URL query and credentials, and without its env values and header values of 8 characters or more.
- **New `querymt/session/tools` method** returning the session's effective tool inventory: the tools offered to the model with their source (built-in, MCP server, provider), the tools left out with the reason (denied by policy, turned off for the session, or shadowed by another tool of the same name), and each MCP server with its origin, status and tool count.
- **New `querymt/session/toolsChanged` notification**, a hint to read the inventory again, sent when a session's MCP servers or their tool lists change, when a tool is turned off or on, and when a turn offers a different tool set.
- **Turning single tools, or all tools of one MCP server, off and on for a session** (built-in, provider and MCP tools; agent-configured and client-supplied servers), kept with the session and the same for all its clients, without changing the agent's tool settings. A turned-off server stays connected; its tools and skills are not offered. Through a new `querymt/session/setToolEnabled` extension method (design D12); a custom ACP v2 config option can report the same state later.
- **OAuth servers that any profile of the agent declares can be attached by a client.** The auth status of an `mcp:<server>` login reports the server's declared URL, and a client-supplied server that asks for OAuth is accepted when the agent configuration or any of the agent's profiles declares it with that name and URL (design D13). The OAuth settings still come from the declaration, never from the client. Declarations of one name that disagree are not accepted, as for signing in.
- **Attached servers work with a `tools` allow-list.** A client-supplied server (a name the agent's own servers do not use) has its tools and skills offered although the agent's allow-list or built-in-only policy would hide them; the deny list still applies. An agent can opt out with `strict_tools = true` (design D14). The desktop chip says so when the agent still leaves a server's tools out.
- New capability flag `features.session_mcp_replace` in `querymt/capabilities`, plus the new method and notification in its lists.

**QueryMT Desktop (querymt-gpui)**

- **Connectors and saved servers are one list.** The agent's OAuth MCP servers ("connectors", signed in to in Settings) are offered next to saved servers in the "Add MCP server…" picker and in Settings → Connectors (not in the `+` menu, review of 6.7). Attaching a connector sends it as a client-supplied HTTP server that asks for OAuth, so it can be attached to a running session, and after signing in a resume brings it in without a new session.
- **Saved MCP servers.** A list of reusable server definitions (stdio command with arguments and environment, or HTTP URL with headers), managed in Settings and from an "Add MCP server…" dialog. The name, transport, command and the URL's host live in the app state file. The full URL, arguments, environment values and header values are stored in the OS credential store through `keyring-core`, never in the state file.
- **The composer's `+` menu attaches MCP servers** to the open session, directly after "Attach files": each saved server is a checkable item, plus "Add MCP server…" (a picker of the saved servers and the connectors, with search and "New server…"). The list itself is managed in Settings → Connectors. The start page offers the same items, and the selection goes into `session/new`.
- Changing the selection sends `session/resume` with the full list. While a turn runs the change is held and sent when the session becomes idle.
- Attached servers are remembered per session and sent again on `session/load` and after an agent restart. A fork starts with the attached servers of its source and sends them when it is opened. After opening a session that has attached servers, the app sends them once more through `session/resume`, so a session that was already running ends up with the same servers.
- Attached servers show as chips in the composer with their status as reported by the agent (pending, connecting, connected with tool count, skipped with the reason and a retry, disconnected, secrets unavailable). Servers attached by another client are shown read-only.
- **Session tools view.** A panel listing the tools the agent can use in the open session, grouped by source, one line per tool with its description on hover, with the tools left out and why, and a switch per tool and per server to turn it off and on for the session. It refreshes on `querymt/session/toolsChanged` and after a server change.
- The MCP items are hidden when the agent does not advertise `session_mcp_replace` and in the browser build, and disabled with a reason for read-only sessions and sessions hosted on another node. The tools view is not offered for sessions hosted on another node.

## Non-goals

- Changing servers of sessions hosted on another mesh node.
- Disconnecting agent-configured servers for one session. They can be turned off (their tools and skills are not offered), but their connection stays.
- Reconnecting agent-configured servers through `session/resume`, including servers skipped for a missing login. They keep their connection state until the session is started again. A connector the client attaches itself is client-supplied and is retried like any other.
- OAuth for servers the user enters in the app. OAuth stays limited to servers the agent's configuration or profiles declare.
- Persisting client-supplied servers in the agent's session database. The client stays the owner of its server list, as in ACP. A session the agent starts again without a client (for example for a scheduled run) has no client-supplied servers.
- Rewriting `session_configured` events that are already stored. Existing session histories keep the values they were written with.
- Adding protocol v2 support to the ACP crates. The behaviour is implemented on today's `session/resume`.
- Making the tools of the agent's own MCP servers visible to agents whose `tools` allow-list or tool policy excludes them. The inventory shows such tools as left out, with the reason. (Servers a client attaches are different: see D14.)
- Secret storage in the browser build.
- querymt-desktop (separate repo) UI work. See Impact.

## Capabilities

### New Capabilities

- `session-mcp-servers`: client-supplied MCP servers of a session: how they are set at creation, replaced in place through `session/resume` on a running session, validated, kept apart from agent-configured servers, shared between clients, and when a change is rejected.
- `session-tool-inventory`: the effective tool set of a session as reported to clients: the `querymt/session/tools` method, its sources and exclusion reasons, the `querymt/session/toolsChanged` notification, and turning tools and whole servers of a session off and on (`querymt/session/setToolEnabled`).
- `desktop-mcp-servers`: QueryMT Desktop's saved MCP servers and the agent's connectors as one list, their secret storage, attaching them to sessions from the composer and start page, and how attached servers are shown and restored.
- `desktop-session-tools`: QueryMT Desktop's view of the tools available in the open session, and its per-tool and per-server switches.

### Modified Capabilities

- `mcp-server-connection`:
  - "MCP servers needing authorization are skipped and reported" now covers the resume response and limits "other connection failures fail session setup" to servers that are not client-supplied.
  - "OAuth applies only to agent-configured servers" and "MCP server settings are validated wherever servers come from" now say that an invalid client-supplied server fails the request, to keep them apart from servers that are skipped.
  - "OAuth applies only to agent-configured servers" also accepts declarations from any profile of the agent (D13).
  - New requirements: client-supplied servers that fail to connect, or take longer than 60 seconds, are skipped and reported; every skipped server carries a `kind`; session events and reported errors carry no MCP server secrets; the auth status of an OAuth MCP server reports its declared URL.

## Impact

- **Packages:**
  - `querymt-agent-runtime` (feature `remote` for the mesh resume path; the rest is unconditional): session materializer, session runtime and MCP tool state, MCP connect code, ACP handlers and event translation, control capabilities and notifications.
  - `querymt-agent-protocol-types`: the `mcp_server_auth_required` event gains an optional `kind` field (additive, typeshare); a new ephemeral `tools_changed` event kind (additive, typeshare); `McpServerInfo` of the `session_configured` event changes shape (**BREAKING**, typeshare). The inventory is not an event.
  - `querymt-agent-core`: `McpServerConfig::server_info` builds the new `McpServerInfo`.
  - `querymt-agent`: the profile runtime manager shares the OAuth MCP servers its profiles declare with the runtimes it builds (D13).
  - `querymt-utils` (feature `secret-store`): the native credential store setup moves into a new crate so the desktop app can share it.
  - New `querymt-keyring-store`: native `keyring-core` store selection (macOS Keychain, Windows Credential Manager, Linux Secret Service / systemd credentials / keyutils), with no dependency on the workspace-hack.
  - `querymt-gpui`: store, composer, start page, settings, new dialog and tools panel. Native-only dependency on `querymt-keyring-store`.
- **ACP and wire shapes:**
  - `session/resume` behaviour on running sessions (new). Duplicate `mcpServers` names rejected with `-32602` (**BREAKING**).
  - `SkippedMcpServer` (typeshare) and the `querymt/session/mcpAuthRequired` params gain an optional `kind` field (additive). Connection failures of client-supplied servers are now reported this way instead of failing the request (**BREAKING**). `session/resume` responses gain `_meta.querymt.skippedMcpServers` (additive).
  - `McpServerInfo` (typeshare, in `session_configured`): `env`, `headers` and `args` are removed, `env_names` and `header_names` are added, `url` loses its query, fragment and credentials (**BREAKING**).
  - New `querymt/session/tools` method and `querymt/session/toolsChanged` notification with new typeshare payload types.
  - `ControlFeatureInfo` (typeshare) gains `session_mcp_replace` (additive, `serde(default)`).
  - `AuthProviderStatus` (typeshare, `_querymt/auth/status`) gains `mcp_url` for `mcp:<server>` entries (additive, omitted otherwise).
  - New `querymt/session/setToolEnabled` method; the inventory's left-out reasons gain `disabled` and its server rows a `disabled` flag (additive).
- **Config, hooks, middleware, session DB schema, Extism contract, Python bindings:** no changes. No new configuration key: the 60-second connect limit is fixed. A server change does not restart the session, so no hook runs for it.
- **Stored sessions:** `session_configured` events written before this change still load; their removed fields are ignored when read and stay in the stored row.
- **Persisted desktop state:** `state.json` gains the saved server list (without URL, arguments or secret values) and per-session attached servers. Old files load with both empty.
- **Dependencies:** `keyring-core` 1.x and the platform stores already in `Cargo.lock`, now also reached from `querymt-gpui` on native targets. The wasm32 desktop build and wasm32-wasip1 provider plugins are unaffected.
- **CHANGELOG.md:** "Unreleased" entries for the resume behaviour, duplicate-name rejection, skipped client server reporting, the `session_configured` shape change and the new methods.
- **querymt-desktop follow-up (separate repo):** handle the new `kind` on skipped MCP servers (connection failures no longer arrive as request errors), read `env_names` / `header_names` instead of `env` / `headers` / `args` from `session_configured`, and optionally adopt `querymt/session/tools`, `querymt/session/toolsChanged` and resume-based server changes. No UI work is planned there in this change.
