# Spec Delta

## Purpose

Lets ACP clients see which tools the agent can actually use in a session, where each one comes from, which tools are left out and why, and when that set changes, and lets them turn single tools, or all tools of one MCP server, of a session off and on.

## ADDED Requirements

### Requirement: Clients can read a session's effective tools
The agent SHALL answer `querymt/session/tools` with params `{ "sessionId" }` for a running session with the tools a local turn of that session would offer the model now, with the same names and descriptions and in the same order. Each tool SHALL carry its source: `builtin`, `provider`, or `mcp` with the server name.

#### Scenario: Built-in and MCP tools are listed
- **WHEN** a session offers built-in tool `read_tool` and tool `search` from MCP server `docs`, and a client calls `querymt/session/tools`
- **THEN** the response lists `read_tool` with source `builtin` and `search` with source `mcp` and server `docs`

#### Scenario: Inventory matches the next turn
- **WHEN** a client reads the inventory of an idle session and then sends a prompt without changing anything
- **THEN** the `tools_available` set of that turn has exactly the tool names of the inventory

### Requirement: The inventory reports tools that are left out
The response SHALL list, separately from the offered tools, each tool that a source provides but the session does not offer, with its source and one reason: `denied` (tool policy, allow or deny list), `disabled` (a client turned it off for the session) or `shadowed` (an earlier source already claimed that name, naming that source). A tool that is both denied and turned off SHALL be reported as `denied`.

#### Scenario: Denied MCP tool
- **WHEN** the session's deny list contains `docs.delete` and server `docs` provides `delete`
- **THEN** `delete` from `docs` is listed as left out with reason `denied`, and is not among the offered tools

#### Scenario: Shadowed MCP tool
- **WHEN** MCP server `fs` provides a tool named `read_tool`, which is also a built-in tool
- **THEN** `read_tool` from `fs` is listed as left out with reason `shadowed`, naming the built-in source

#### Scenario: MCP tools excluded by tool policy
- **WHEN** an agent's tool policy offers built-in tools only, the session has agent-provided server `docs` (or `strict_tools` is set and `docs` is client-supplied)
- **THEN** every tool of `docs` is listed as left out with reason `denied`

Client-supplied servers are admitted past the allow-list and the policy unless `strict_tools` is set (session-mcp-servers / Attached servers are not hidden by the agent's tool allow-list); their tools are then offered, not left out.

### Requirement: A claimed name shadows later tools
A tool whose name an earlier source already claimed SHALL be reported as `shadowed`, even when it is also denied or turned off, and even when the claiming tool is itself left out as `denied` or `disabled`.

#### Scenario: Denied built-in still shadows
- **WHEN** the session's deny list contains built-in tool `search` and MCP server `docs` also provides `search`
- **THEN** the built-in `search` is listed as left out with reason `denied`, `search` from `docs` is listed as left out with reason `shadowed` naming the built-in source, and no `search` is offered

#### Scenario: Turned-off built-in still shadows
- **WHEN** a client turned off built-in tool `search` and MCP server `docs` also provides `search`
- **THEN** the built-in `search` is listed as left out with reason `disabled`, `search` from `docs` is listed as left out with reason `shadowed`, and no `search` is offered

### Requirement: Clients turn single tools of a session off and on
The agent SHALL answer `querymt/session/setToolEnabled` with params `{ "sessionId", "tool": { "name", "source" }, "enabled" }` by turning that built-in, provider or MCP tool of the running session off or on, the source being `builtin`, `provider`, or `mcp` with the server name. A turned-off tool SHALL NOT be offered from the next model call on and SHALL be reported as left out with reason `disabled`. Turning on a tool the tool settings deny SHALL leave it `denied`.

#### Scenario: Turn off an MCP tool
- **WHEN** server `docs` offers `search` and a client turns off `search` from `docs`
- **THEN** the next turn does not offer `search`, and the inventory lists `search` from `docs` as left out with reason `disabled`

#### Scenario: Turn it on again
- **WHEN** a client turned off `search` from `docs` and then turns it on
- **THEN** the next turn offers `search` from `docs` again

#### Scenario: Turn off a built-in tool
- **WHEN** a client turns off built-in tool `shell`
- **THEN** the next turn does not offer `shell`, and the inventory lists it as left out with reason `disabled`

#### Scenario: Turning on does not override the tool settings
- **WHEN** the session's deny list contains `docs.delete` and a client turns `delete` from `docs` on
- **THEN** `delete` from `docs` stays left out with reason `denied`

### Requirement: Clients turn all tools of an MCP server off and on
The agent SHALL answer `querymt/session/setToolEnabled` with params `{ "sessionId", "server", "enabled" }` by turning every tool of that MCP server off or on for the session, agent-provided and client-supplied servers alike, including tools the server announces later. The server SHALL stay connected, and its tools SHALL be reported as left out with reason `disabled`. Turning the server on SHALL NOT turn on tools that were turned off one by one.

#### Scenario: Turn off a server of the profile
- **WHEN** agent-configured server `linear` offers `create_issue` and a client turns off server `linear`
- **THEN** the next turn offers no tool of `linear`, the inventory lists `create_issue` from `linear` with reason `disabled` and `linear` with `disabled: true` and status `connected`

#### Scenario: Turn the server on again
- **WHEN** a client turned off server `linear` and then turns it on
- **THEN** the next turn offers the tools of `linear` again without reconnecting it

### Requirement: A turned-off server offers no skills and says so
The skills of a turned-off MCP server SHALL NOT be offered, and its inventory server row SHALL report `disabled: true`.

#### Scenario: Skills of a turned-off server
- **WHEN** server `docs` provides skill `guide` and a client turns off server `docs`
- **THEN** the next turn does not list `guide`, and the inventory reports `docs` with `disabled: true`

### Requirement: Turned-off tools belong to the session
The set of turned-off tools and servers SHALL belong to the session and be the same for every client of the session. It SHALL be kept when the session is unloaded and loaded again and when the agent restarts, and when an MCP server is detached and attached again. It SHALL NOT change the agent's tool settings.

#### Scenario: Turned-off tools survive a reload
- **WHEN** a client turned off `search` from `docs`, the session is unloaded and then loaded again with `docs`
- **THEN** the inventory lists `search` from `docs` as left out with reason `disabled`

#### Scenario: Another client sees the change
- **WHEN** two clients are attached to a session and one turns off `search` from `docs`
- **THEN** the other client's next inventory lists `search` from `docs` with reason `disabled`

### Requirement: Turning tools off is rejected where it cannot apply
The agent SHALL reject turning a tool off or on for a session that is not running on it, for a session hosted on another mesh node, and for a client with read-only access to the session, and SHALL leave the session's tools unchanged. Params with neither or both of `tool` and `server` SHALL fail with `-32602`.

#### Scenario: Session hosted on another node
- **WHEN** a client turns off a tool of a session hosted on another mesh node
- **THEN** the request fails and the session's tools are unchanged

### Requirement: Tool names are claimed in a fixed order
Sources SHALL claim tool names in this order: built-in tools, MCP servers in the session's server order (agent-provided servers before client-supplied ones, client-supplied ones in the order of the request), provider tools. A source that the tool policy excludes SHALL claim no names. The order SHALL NOT depend on when a server was connected.

#### Scenario: Two MCP servers with the same tool name
- **WHEN** agent-configured server `fs` and client-supplied server `docs` both provide `search`
- **THEN** `search` from `fs` is offered and `search` from `docs` is listed as left out with reason `shadowed`, naming `fs`

#### Scenario: Same precedence after a server was attached later
- **WHEN** client-supplied servers `a` and `b`, in that order, both provide `search`, and `a` was added through a resume after `b` was already connected
- **THEN** `search` from `a` is offered and `search` from `b` is listed as left out with reason `shadowed`, naming `a`

### Requirement: A call runs the tool offered for its name
A tool call SHALL run the tool that claims its name in the inventory, with that tool's parameter schema and scheduling. A call of a name that no source the tool policy includes provides, or that resolves to a provider which lists its tools and does not list that name, SHALL NOT run and SHALL get an error result saying the tool is not available. This applies to names that an earlier tool list sent to the model offered as well.

#### Scenario: Excluded source of the same name
- **WHEN** the policy includes built-in tools only, agent server `fs` and attached client server `docs` both provide `search`, and the model calls `search`
- **THEN** `search` of `docs` runs

#### Scenario: Tool of an excluded source
- **WHEN** the policy includes built-in tools only and the model calls a tool that only a non-attached agent server provides
- **THEN** the call does not run and its result says the tool is not available

#### Scenario: Built-in name under a provider-only policy
- **WHEN** the policy includes provider tools only and an attached server provides `question`
- **THEN** a call of `question` runs that server's tool and is not treated as a clarification answer

### Requirement: The inventory reports the session's MCP servers
The response SHALL list each MCP server of the session with its origin (`agent` or `client`), its status (`connected`, `skipped`, or `disconnected` when its connection ended after it was connected), whether a client turned it off (`disabled`), the number of tools it provides, and, for a skipped server, the skip kind and error text. The response SHALL NOT contain a server's arguments, URL, environment variable values or header values.

#### Scenario: Connected and skipped servers
- **WHEN** a session has agent-configured server `linear` skipped for missing login and client-supplied server `docs` connected with three tools
- **THEN** the response lists `linear` with origin `agent`, status `skipped` and kind `auth_required`, and `docs` with origin `client`, status `connected` and tool count 3

#### Scenario: Disconnected server
- **WHEN** the process of connected client-supplied stdio server `docs` exits and a client then calls `querymt/session/tools`
- **THEN** the response lists `docs` with status `disconnected`

#### Scenario: Secrets are not reported
- **WHEN** a client-supplied stdio server has argument `--token=abc123` and environment variable `API_KEY` with value `secret123`
- **THEN** the inventory response contains neither `abc123` nor `secret123`

### Requirement: The inventory covers every session running on the agent
The agent SHALL answer `querymt/session/tools` for every session that is running on it, including sessions run by one of its profiles or by one of its member agents.

#### Scenario: Session of a profile
- **WHEN** a session bound to a profile is running and a client calls `querymt/session/tools` for it
- **THEN** the response lists that session's tools and servers

### Requirement: Unknown sessions are rejected
`querymt/session/tools` for a session that is not running on this agent, or that is hosted on another mesh node, SHALL fail with error code `-32002` and SHALL NOT load or start the session.

#### Scenario: Session not loaded
- **WHEN** a client calls `querymt/session/tools` for a stored session that is not running
- **THEN** the request fails with `-32002` and the session stays unloaded

#### Scenario: Session hosted on another node
- **WHEN** a client calls `querymt/session/tools` for a session hosted on another mesh node
- **THEN** the request fails with `-32002` and an error stating that the tools of remote sessions cannot be read

### Requirement: Clients are told when the effective tools change
The agent SHALL send `querymt/session/toolsChanged` with `{ "session_id" }` when a resume changed the session's MCP servers, when an MCP server's changed tool list was read, when a tool was turned off or on, and when a turn offers a different tool set than the previous turn. It is a hint to read the inventory again. It SHALL NOT be sent for a resume that changed no server, nor for a turn that offers the same tools as the previous one.

#### Scenario: Server tool list changed during a session
- **WHEN** MCP server `docs` announces a new tool while the session is idle
- **THEN** clients of the session receive `querymt/session/toolsChanged` without a prompt being sent

#### Scenario: Servers replaced through resume
- **WHEN** a resume replaces the client-supplied servers of a running session
- **THEN** clients of the session receive `querymt/session/toolsChanged`

#### Scenario: Resume without a server change
- **WHEN** a client resumes a running session with an unchanged list and nothing is reconnected
- **THEN** no `querymt/session/toolsChanged` is sent

#### Scenario: Tool turned off
- **WHEN** a client turns off `search` from `docs`
- **THEN** clients of the session receive `querymt/session/toolsChanged` without a prompt being sent

#### Scenario: Tool settings changed between turns
- **WHEN** the session's deny list changes between two turns so that the second turn offers fewer tools
- **THEN** clients of the session receive `querymt/session/toolsChanged` for the second turn

#### Scenario: No change, no notification
- **WHEN** two consecutive turns offer the same tools
- **THEN** no `querymt/session/toolsChanged` is sent for the second turn

### Requirement: Agents advertise the inventory
The agent SHALL list `querymt/session/tools` in the `methods` and `querymt/session/toolsChanged` in the `notifications` of its `querymt/capabilities` response.

#### Scenario: Inventory is advertised
- **WHEN** a client calls `querymt/capabilities`
- **THEN** `methods` contains `querymt/session/tools` and `notifications` contains `querymt/session/toolsChanged`

### Requirement: Agents advertise turning tools off
The agent SHALL list `querymt/session/setToolEnabled` in the `methods` of its `querymt/capabilities` response.

#### Scenario: Tool switching is advertised
- **WHEN** a client calls `querymt/capabilities`
- **THEN** `methods` contains `querymt/session/setToolEnabled`
