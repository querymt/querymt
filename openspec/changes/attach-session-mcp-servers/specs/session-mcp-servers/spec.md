# Spec Delta

## Purpose

Defines the MCP servers an ACP client supplies for a session: how they are set when the session is created or reopened, how a client replaces them on a running session through `session/resume` without restarting it, and how they relate to servers the agent provides itself.

## ADDED Requirements

### Requirement: Client-supplied server names are unique
The agent SHALL reject a `session/new`, `session/load` or `session/resume` request whose `mcpServers` contains two servers with the same `name`, with error code `-32602` and an error naming the duplicate. The session SHALL NOT be created, loaded or changed.

#### Scenario: Duplicate names on new session
- **WHEN** a client sends `session/new` with two `mcpServers` entries named `docs`
- **THEN** the request fails with `-32602` naming `docs` and no session is created

#### Scenario: Duplicate names on resume of a running session
- **WHEN** a client sends `session/resume` for a running session with two `mcpServers` entries named `docs`
- **THEN** the request fails with `-32602` naming `docs` and the session keeps its servers and tools

### Requirement: Resume replaces the client-supplied servers of a running idle session
WHEN a client sends `session/resume` for a session that is already running on this agent and is idle, and its `mcpServers` differs from the client-supplied servers the session currently uses, THEN the agent SHALL connect the added and changed servers, disconnect the dropped ones and answer like any successful resume. Tools and skills of dropped servers SHALL no longer be offered.

#### Scenario: Server added on resume
- **WHEN** a running idle session was started with no client-supplied servers and the client resumes it with `mcpServers` containing a working server `docs`
- **THEN** the resume succeeds and the next turn offers the tools of `docs`

#### Scenario: Server removed on resume
- **WHEN** a running idle session uses client-supplied servers `docs` and `search` and the client resumes it with only `docs`
- **THEN** the resume succeeds, the `search` server process or connection is closed, and the next turn offers no tool from `search`

#### Scenario: Server settings changed on resume
- **WHEN** a running idle session uses client-supplied HTTP server `docs` and the client resumes it with `docs` carrying a different header value
- **THEN** the old `docs` connection is closed and the next turn calls `docs` with the new header value

#### Scenario: Conversation continues after a server change
- **WHEN** a client changes the servers of a running idle session through `session/resume` and then sends a prompt
- **THEN** the prompt runs in the same session with its earlier history, mode and model

### Requirement: A server change leaves the rest of the session running
Replacing client-supplied servers SHALL NOT restart the session and SHALL NOT reconnect a connected server whose settings did not change. Approvals the user gave for the rest of the session SHALL stay in effect, and no session start or session end hook SHALL run because of the change.

#### Scenario: Unchanged servers keep their connection
- **WHEN** a running idle session uses client-supplied stdio server `docs` and agent-configured stdio server `linear`, and the client resumes it with `docs` and a new server `search`
- **THEN** the `docs` and `linear` processes are the same processes as before the resume

#### Scenario: Session approvals are kept
- **WHEN** the user allowed tool `shell` for the rest of the session, a resume then adds server `docs`, and the next turn calls `shell`
- **THEN** the call runs without asking for approval again

#### Scenario: No hook runs for a server change
- **WHEN** an agent has a session start hook and a resume changes the servers of a running idle session
- **THEN** the session start hook does not run

### Requirement: Resume with an unchanged server list reconnects nothing
WHEN a client resumes a running session with the client-supplied servers it already uses and all of them are connected, THEN the agent SHALL NOT connect or disconnect any MCP server. Two lists SHALL count as the same when they have the same server names with the same settings; the order of the servers, of a server's environment variables and of its headers SHALL NOT matter. The order of a server's arguments SHALL matter.

#### Scenario: Same list again
- **WHEN** a client resumes a running session with exactly the servers it was created with
- **THEN** the resume succeeds and no MCP server of the session is restarted

#### Scenario: Same list in another order
- **WHEN** a client resumes a running session with the same servers in reverse order and with the environment variables of one server listed in another order
- **THEN** the resume succeeds and no MCP server of the session is restarted

### Requirement: Resume retries client-supplied servers that are not connected
WHEN a resume carries a client-supplied server that the session already has with the same settings, and that server is skipped or its connection has ended, THEN the agent SHALL try to connect it again and SHALL report the outcome like for a newly added server.

#### Scenario: Skipped server retried
- **WHEN** client-supplied server `docs` was skipped because its command was missing, the command is installed, and the client resumes the idle session with the same list
- **THEN** `docs` is connected and the next turn offers its tools

#### Scenario: Disconnected server reconnected
- **WHEN** the process of client-supplied stdio server `docs` exited after it was connected and the client resumes the idle session with the same list
- **THEN** a new `docs` process is started and the next turn offers its tools

### Requirement: Agent-provided servers are not affected by a client server change
Replacing the client-supplied servers SHALL keep every MCP server that does not come from the client: servers from the agent configuration, from `.agents/mcp.json` and from runtime attachments. An empty or omitted `mcpServers` on resume SHALL remove only client-supplied servers.

#### Scenario: Empty list keeps configured servers
- **WHEN** an agent configures MCP server `linear`, a running idle session also uses client-supplied server `docs`, and the client resumes it with `mcpServers: []`
- **THEN** the next turn offers the tools of `linear` and none of `docs`

### Requirement: Removing an overriding server restores the agent-provided one
WHILE a client-supplied server has the same name as an agent-provided server, the session SHALL use the client-supplied one. WHEN a resume no longer carries it, THEN the agent SHALL connect the agent-provided server of that name again. IF that connection fails in a way that would fail session setup, THEN the resume SHALL fail with that error and the session SHALL keep the servers it had before the request.

#### Scenario: Override removed
- **WHEN** an agent configures server `docs`, a running idle session uses a client-supplied `docs` with another URL, and the client resumes it with `mcpServers: []`
- **THEN** the next turn offers the tools of the agent-configured `docs`

#### Scenario: Restoring the agent-provided server fails
- **WHEN** the same resume is sent while the agent-configured `docs` cannot be reached
- **THEN** the resume fails with the connection error and the session still offers the tools of the client-supplied `docs`

### Requirement: Server changes are rejected while a turn runs
WHEN a client resumes a running session with a changed client-supplied server list while a turn of that session is in progress, THEN the agent SHALL reject the request with an error stating that MCP servers can only change while the session is idle, and the running turn and the session's servers SHALL be unaffected.

#### Scenario: Change during a turn
- **WHEN** a session is running a turn and the client resumes it with an added server
- **THEN** the request fails with the idle-only error and the turn continues with its original tools

### Requirement: Prompts wait for a server change in progress
WHEN a prompt arrives while the agent is applying a server change to the session, THEN the prompt SHALL start after the change is complete and SHALL be offered the tools of the new server list.

#### Scenario: Prompt during a server change
- **WHEN** a resume adding slow-starting server `docs` is still in progress and a client sends a prompt
- **THEN** the prompt is not rejected, starts after the resume has answered, and is offered the tools of `docs`

### Requirement: Client-supplied servers are shared by the clients of a session
The client-supplied servers of a running session SHALL be one list for all clients attached to it. A resume from any client SHALL replace that list for all of them, and every attached client SHALL receive `querymt/session/toolsChanged` when the servers changed.

#### Scenario: Second client replaces the list
- **WHEN** client A attached `docs` to a running idle session and client B resumes the same session with only `search`
- **THEN** the session offers the tools of `search` and none of `docs`, and client A receives `querymt/session/toolsChanged`

### Requirement: Load does not change the servers of a running session
`session/load` for a session that is already running SHALL keep the session's current client-supplied servers, whatever `mcpServers` it carries. For a session that is not running, `session/load` and `session/resume` SHALL start it with the request's servers, as before.

#### Scenario: Reopen with an empty list
- **WHEN** a running session uses client-supplied server `docs` and a client sends `session/load` with `mcpServers: []`
- **THEN** the session still offers the tools of `docs`

#### Scenario: Reload after the session was unloaded
- **WHEN** a session is not running and a client sends `session/load` with server `docs`
- **THEN** the session starts with the tools of `docs`

### Requirement: Invalid servers leave the running session unchanged
WHEN a resume carries a client-supplied server that fails validation (unsupported transport, invalid settings, OAuth not declared in the agent configuration), THEN the agent SHALL reject the request with an error naming the server, and the running session SHALL keep its previous servers.

#### Scenario: Invalid server on resume
- **WHEN** a client resumes a running idle session with an HTTP server that has an empty socket path
- **THEN** the request fails naming that server and the session keeps offering its previous tools

### Requirement: Client-supplied servers are not applied to remote-hosted sessions
WHEN a client resumes a session that is hosted on another mesh node with a non-empty `mcpServers`, THEN the agent SHALL resume the session as it does without servers, SHALL NOT connect the servers and SHALL NOT start the session locally. The response SHALL report each requested server in `_meta.querymt.skippedMcpServers` with kind `unsupported_remote`.

#### Scenario: Remote-hosted session
- **WHEN** a client resumes a session hosted on another mesh node with `mcpServers` containing `docs`
- **THEN** the resume succeeds, the session keeps running on its node without `docs`, and the response reports `docs` with kind `unsupported_remote`

#### Scenario: Remote-hosted session without servers
- **WHEN** a client resumes a session hosted on another mesh node with `mcpServers: []`
- **THEN** the resume succeeds and the response reports no skipped server

### Requirement: Agents advertise server replacement
The agent SHALL report `features.session_mcp_replace: true` in its `querymt/capabilities` response when it supports replacing client-supplied servers through `session/resume`.

#### Scenario: Capability is advertised
- **WHEN** a client calls `querymt/capabilities`
- **THEN** the response has `features.session_mcp_replace` set to `true`
