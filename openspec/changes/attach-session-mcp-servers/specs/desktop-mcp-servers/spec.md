# Spec Delta

## Purpose

Defines how QueryMT Desktop keeps a list of the user's own MCP servers, stores their secrets, and attaches them to new and open sessions from the composer, including how attached servers are shown, applied and restored.

## ADDED Requirements

### Requirement: Users keep a list of saved MCP servers
QueryMT Desktop SHALL let the user add, edit and delete saved MCP servers. A saved server SHALL have a name unique within the list and either a stdio transport (absolute command path, arguments, environment variables) or an HTTP transport (URL, headers). The list SHALL persist across app restarts.

#### Scenario: Add a stdio server
- **WHEN** the user adds a server `docs` with command `/usr/local/bin/docs-mcp` and argument `--stdio`
- **THEN** `docs` appears in the saved list and is still there after the app restarts

#### Scenario: Duplicate saved name
- **WHEN** the user tries to save a second server named `docs`
- **THEN** the form shows that the name is already used and does not save

#### Scenario: Relative command path
- **WHEN** the user enters `docs-mcp` as the command of a stdio server
- **THEN** the form shows that the command must be an absolute path and does not save

### Requirement: Secret values are kept in the OS credential store
The URL, arguments, environment variable values and header values of saved servers SHALL be stored in the operating system's credential store and SHALL NOT be written to the app's state file or logs. The state file SHALL hold only a server's name, transport, command, the host of its URL, and the names of its environment variables and headers. Deleting a saved server SHALL delete its stored secrets.

#### Scenario: State file has no secrets
- **WHEN** the user saves server `api` with URL `https://mcp.example.com/mcp?key=abc123` and header `Authorization: Bearer token123`
- **THEN** the app state file names the host `mcp.example.com` and the header `Authorization`, and contains neither `abc123` nor `token123`

#### Scenario: Arguments are not in the state file
- **WHEN** the user saves stdio server `docs` with argument `--token=abc123`
- **THEN** the app state file does not contain `abc123`

#### Scenario: Secrets survive a restart
- **WHEN** the app restarts after saving server `api` with a header value
- **THEN** attaching `api` to a session sends its URL and that header value to the agent

#### Scenario: Delete removes secrets
- **WHEN** the user deletes saved server `api`
- **THEN** its URL and header values are removed from the credential store

#### Scenario: Credential store unavailable
- **WHEN** the credential store cannot be used while saving a server
- **THEN** the server is not saved and the form shows that its secrets could not be stored

### Requirement: A server whose secrets cannot be read is not sent
WHEN the stored secrets of an attached server are missing or cannot be read, THEN the app SHALL leave that server out of the request, SHALL send the session's other attached servers, and SHALL show the server as attached with its secrets unavailable, with a way to try again and to edit it.

#### Scenario: Secrets missing when a session is reopened
- **WHEN** `docs` and `api` are attached to a session, the credential store no longer has the entry of `api`, and the user opens the session
- **THEN** the `session/load` request carries `docs` and not `api`, and the `api` chip shows that its secrets are unavailable

### Requirement: The composer's add menu attaches saved servers to the open session
The `+` menu of the session composer SHALL list every saved server as a checkable item, checked when attached to the open session, plus "Add MCP server…" and "Manage MCP servers…". Checking or unchecking an item SHALL change the session's attached servers and send the session's full attached list to the agent.

#### Scenario: Attach a server to the open session
- **WHEN** the open session is idle and the user checks `docs` in the `+` menu
- **THEN** the app sends `session/resume` for that session with `mcpServers` containing `docs`, with its stored settings and secret values, and without `replayFrom`

#### Scenario: Detach a server
- **WHEN** `docs` and `search` are attached to the idle open session and the user unchecks `search`
- **THEN** the app sends `session/resume` with `mcpServers` containing only `docs`

#### Scenario: Add and attach from the dialog
- **WHEN** the user opens "Add MCP server…" from the session composer, fills in a valid server and confirms with "Add and attach"
- **THEN** the server is saved and attached to the open session

### Requirement: Changes during a turn are applied when the session is idle
WHEN the user changes the attached servers while the open session runs a turn, THEN the app SHALL keep the change pending, show it as pending, and send it once the session becomes idle. Only the latest pending selection SHALL be sent.

#### Scenario: Attach during a turn
- **WHEN** the session is running and the user checks `docs`
- **THEN** no `session/resume` is sent until the turn ends, the `docs` chip shows that it applies after the turn, and the app sends `session/resume` with `docs` when the session becomes idle

#### Scenario: Several changes during a turn
- **WHEN** during one turn the user checks `docs` and then unchecks it again
- **THEN** no `session/resume` is sent after the turn, because the selection equals the applied one

### Requirement: Attached servers are shown with their state
The composer SHALL show each server attached to the open session as a chip with its name, a remove control and its state: pending, connecting, connected with its tool count, skipped with the agent's reason, disconnected, or secrets unavailable. The state of an applied server SHALL be the one the agent reports for the session. A skipped or disconnected chip SHALL offer a retry that sends the session's list again.

#### Scenario: Connected server chip
- **WHEN** a resume attaching `docs` succeeds and the agent reports `docs` connected with 4 tools
- **THEN** the `docs` chip shows it is connected with 4 tools

#### Scenario: Skipped server chip
- **WHEN** a resume attaching `docs` succeeds and the agent reports `docs` skipped because it failed to connect
- **THEN** the `docs` chip shows that it is unavailable, with the agent's error text

#### Scenario: Retry a skipped server
- **WHEN** the `docs` chip shows that it is unavailable and the user chooses its retry
- **THEN** the app sends `session/resume` with the session's unchanged list and the chip shows the state the agent reports afterwards

### Requirement: The app shows what the agent reports after a change
After every answer to a `session/resume` that carries a server change, success or error, the app SHALL read the session's servers from the agent and show those as attached. WHEN the agent rejected the change, THEN the app SHALL also show the agent's error. IF the session's servers cannot be read, THEN the app SHALL show the selection from before the change.

#### Scenario: Rejected change
- **WHEN** the agent rejects the resume that attaches `docs` and reports no `docs` for the session
- **THEN** `docs` is shown as not attached and the composer shows the agent's error

#### Scenario: Answer lost but change applied
- **WHEN** the connection drops before the answer to a resume attaching `docs` arrives, and after reconnecting the agent reports `docs` connected for the session
- **THEN** `docs` is shown as attached and connected

### Requirement: Attached servers are restored with the session
The app SHALL remember each session's attached servers across app restarts, by a reference that survives renaming the saved server, and SHALL send them on every `session/load` and `session/resume` of that session. A fork SHALL start with the attached servers of the session it was forked from. An attached server whose saved definition was deleted SHALL be left out of requests and shown as missing.

#### Scenario: Reopen after an app restart
- **WHEN** `docs` was attached to a session, the app restarts and the user opens that session
- **THEN** the `session/load` request carries `docs` in `mcpServers`

#### Scenario: Fork keeps attached servers
- **WHEN** the user forks a session that has `docs` attached
- **THEN** the fork shows `docs` attached and the `session/load` that opens the fork carries `docs` in `mcpServers`

#### Scenario: Saved server deleted
- **WHEN** `docs` is attached to a session and the user deletes saved server `docs`
- **THEN** later requests for that session do not carry `docs`, and the session shows `docs` as missing

#### Scenario: Renamed server stays attached
- **WHEN** `docs` is attached to a session and the user renames the saved server to `handbook`
- **THEN** the session shows `handbook` attached and later requests for that session carry `handbook`

### Requirement: Opening a session brings the agent's servers in line
WHEN a `session/load` of a session that has attached servers succeeds, THEN the app SHALL send `session/resume` with the same list, held until the session is idle like any other change, so that a session which was already running uses them. WHEN the session has no attached servers, THEN the app SHALL NOT send that resume.

#### Scenario: Session was already running
- **WHEN** `docs` is attached to a session that is already running on the agent without it, and the user opens the session
- **THEN** after the `session/load` answer the app sends `session/resume` with `docs`, and the `docs` chip shows the state the agent reports

#### Scenario: Session without attached servers
- **WHEN** the user opens a session that has no attached servers
- **THEN** the app sends `session/load` and no `session/resume`

### Requirement: Servers attached by another client are shown and kept
WHEN the agent reports client-supplied servers that are not among the session's attached servers, THEN the app SHALL show them as attached by another client, without a remove control, and SHALL NOT send a request only to remove them. WHEN the user then changes the session's servers, THEN the app SHALL ask for confirmation naming the servers that the change removes.

#### Scenario: Server attached elsewhere
- **WHEN** the user opens a session that has no attached servers in this app and the agent reports client-supplied server `search`
- **THEN** a `search` chip shows that another client attached it, and no `session/resume` is sent

#### Scenario: Change replaces servers attached elsewhere
- **WHEN** that session is open and the user checks `docs` in the `+` menu
- **THEN** the app asks for confirmation naming `search`, and after the user confirms it sends `session/resume` with `mcpServers` containing only `docs`

### Requirement: Editing a saved server updates the sessions that use it
WHEN the user saves a change to the settings of a saved server that is attached to an open session, THEN the app SHALL send that session's list again with the new settings, held until the session is idle like any other change. Sessions that are not open SHALL get the new settings the next time they are opened.

#### Scenario: Edit an attached server
- **WHEN** `api` is attached to the idle open session and the user saves a new header value for `api`
- **THEN** the app sends `session/resume` for that session with `api` carrying the new header value

### Requirement: The start page attaches servers to the new session
The start page composer's `+` menu SHALL offer the same saved servers. The servers checked there SHALL be sent in `mcpServers` of `session/new` and SHALL become the new session's attached servers.

#### Scenario: New session with a server
- **WHEN** the user checks `docs` on the start page and sends the first prompt
- **THEN** the `session/new` request carries `docs` in `mcpServers` and the new session shows `docs` attached

### Requirement: MCP attachment is offered only where it works
The MCP items SHALL be hidden when the session's agent does not report `features.session_mcp_replace` and in the browser build. They SHALL be shown disabled, with the reason, for read-only sessions, for sessions hosted on another node, and while the agent is disconnected. For sessions hosted on another node the app SHALL send no MCP servers.

#### Scenario: Agent without support
- **WHEN** the open session's agent does not report `features.session_mcp_replace`
- **THEN** the `+` menu contains "Attach files" and no MCP items

#### Scenario: Read-only session
- **WHEN** the open session is read-only
- **THEN** the MCP items are disabled and say that this session cannot be changed

#### Scenario: Session on another node
- **WHEN** the open session is hosted on another node
- **THEN** the MCP items are disabled and say that servers cannot be attached to remote sessions, and requests for that session carry `mcpServers: []`

#### Scenario: Browser build
- **WHEN** the app runs in the browser
- **THEN** the `+` menu contains no MCP items
