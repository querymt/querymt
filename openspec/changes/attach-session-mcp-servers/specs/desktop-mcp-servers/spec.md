# Spec Delta

## Purpose

Defines how QueryMT Desktop keeps a list of the user's own MCP servers, stores their secrets, offers them together with the agent's OAuth MCP servers (connectors), and attaches them to new and open sessions from the composer, including how attached servers are shown, applied and restored.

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

### Requirement: Connectors are offered like saved servers
The agent's OAuth MCP servers whose auth status carries a URL (connectors) SHALL be offered in the "Add MCP server…" picker and in Settings → Connectors, in one list with the saved servers ordered by name, without a separate group. They SHALL NOT be listed in the `+` menu (review of 6.7: the picker is the way to find one). Attaching a connector SHALL send it as an HTTP server with its URL, no headers and the OAuth marker `_meta.querymt.auth`.

#### Scenario: Connector in the picker
- **WHEN** the agent's auth status lists `mcp:linear` with a URL and `docs` is saved
- **THEN** the "Add MCP server…" picker lists `docs` and `linear`, and the `+` menu lists `docs` and not `linear`

#### Scenario: Attach a connector to a running session
- **WHEN** the open session is idle and the user chooses `linear` in the picker
- **THEN** the app sends `session/resume` with `mcpServers` containing an HTTP server `linear` with the connector's URL and `_meta.querymt.auth`

### Requirement: Connectors that cannot be attached say why
An attached connector the agent no longer lists SHALL be shown as missing, like a deleted saved server. A connector that the session's own profile provides (reported by the agent as an agent-provided server of the session) SHALL be shown in the picker as already attached, marked as coming from the profile, and choosing it SHALL change nothing.

#### Scenario: Connector no longer listed
- **WHEN** `linear` is attached to a session and the agent's auth status no longer lists `mcp:linear`
- **THEN** later requests for that session do not carry `linear`, and the session shows `linear` as missing

#### Scenario: Connector of the session's profile
- **WHEN** the agent reports `linear` as an agent-provided server of the open session
- **THEN** the picker shows `linear` as attached, marked as coming from the profile, and choosing it sends no request


### Requirement: Connectors of the launch profile come from the profile
On the start page, a connector that the launch profile declares (the agent's active profile when none is chosen), as the auth status reports, SHALL be shown in the picker as already attached and marked as coming from the profile, and choosing it SHALL select nothing. For an agent without profiles, the same SHALL hold for a connector that its configuration declares.

#### Scenario: Connector of the launch profile
- **WHEN** the start page launches on profile `work` and the auth status reports that `work` declares `linear`
- **THEN** the start page's picker shows `linear` as attached, marked as coming from the profile, and choosing it selects nothing

### Requirement: Signing in to an attached connector applies it to the session
WHEN a connector attached by this app was skipped because it needs sign-in and the user then signs in, THEN the session's notice SHALL offer to use it in this session, which sends the session's list again, instead of starting a new session.

#### Scenario: Sign in after attaching
- **WHEN** `linear` is attached to the open session, the agent skipped it for a missing login, and the user signs in from the notice
- **THEN** the notice offers "Use in this session", and choosing it sends `session/resume` with the session's list

### Requirement: A server whose tools the agent leaves out says so
WHEN an attached server is connected and the agent's inventory lists tools of it as left out and offers none of them, THEN its chip SHALL say that the agent's tool settings leave its tools out, instead of showing a plain tool count.

#### Scenario: Tools hidden by the agent's settings
- **WHEN** `docs` is attached and connected, and the inventory lists all 4 of its tools as left out with reason `denied`
- **THEN** the `docs` chip says that the agent's tool settings leave its tools out

#### Scenario: Tools offered
- **WHEN** `docs` is connected and the inventory offers its tools
- **THEN** the chip shows the tool count as before

### Requirement: A server whose secrets cannot be read is not sent
WHEN the stored secrets of an attached server are missing or cannot be read, THEN the app SHALL leave that server out of the request, SHALL send the session's other attached servers, and SHALL show the server as attached with its secrets unavailable, with a way to try again and to edit it. Editing such a server SHALL NOT save its unread values as empty: the save SHALL wait until each variable and header value is entered again.

#### Scenario: Secrets missing when a session is reopened
- **WHEN** `docs` and `api` are attached to a session, the credential store no longer has the entry of `api`, and the user opens the session
- **THEN** the `session/load` request carries `docs` and not `api`, and the `api` chip shows that its secrets are unavailable

#### Scenario: Edit a server whose secrets cannot be read
- **WHEN** the stored secrets of `api` cannot be read, the user opens its edit dialog and saves with its `Authorization` header value left blank
- **THEN** the save is refused with an error asking for the `Authorization` value again, and the stored value is unchanged

### Requirement: The composer's add menu attaches saved servers to the open session
The `+` menu of the session composer SHALL list, directly after "Attach files" and without a separator or group label, every saved server (not the connectors) as a checkable item, checked when attached to the open session, plus "Add MCP server…". The menu SHALL NOT have a "Manage MCP servers…" item; the saved servers are managed in Settings → Connectors. Checking or unchecking an item SHALL change the session's attached servers and send the session's full attached list to the agent.

#### Scenario: Menu items follow "Attach files"
- **WHEN** the user opens the `+` menu of a session whose agent can replace servers and `docs` is saved
- **THEN** the items are "Attach files", `docs` and "Add MCP server…", with no separator, no "MCP servers" label and no "Manage MCP servers…" item

#### Scenario: Attach a server to the open session
- **WHEN** the open session is idle and the user checks `docs` in the `+` menu
- **THEN** the app sends `session/resume` for that session with `mcpServers` containing `docs`, with its stored settings and secret values, and without `replayFrom`

#### Scenario: Detach a server
- **WHEN** `docs` and `search` are attached to the idle open session and the user unchecks `search`
- **THEN** the app sends `session/resume` with `mcpServers` containing only `docs`

### Requirement: "Add MCP server…" offers the saved servers
"Add MCP server…" SHALL open a picker of the saved servers and connectors with a search field, each server shown with its name and its command or URL host and marked when already attached, and a "New server…" action that opens the form for a new server. Choosing a server SHALL attach it the same way as checking it in the menu. When there are no saved servers and no connectors, "Add MCP server…" SHALL open the form directly.

#### Scenario: Attach a saved server from the picker
- **WHEN** `docs` and `search` are saved, neither is attached to the idle open session, and the user opens "Add MCP server…" and chooses `search`
- **THEN** the app sends `session/resume` with `mcpServers` containing `search`

#### Scenario: Find a saved server by name
- **WHEN** `docs` and `search` are saved and the user types `sea` into the picker's search field
- **THEN** the picker shows `search` and not `docs`

#### Scenario: Add and attach from the dialog
- **WHEN** the user opens "Add MCP server…" from the session composer, chooses "New server…" (or has no saved servers), fills in a valid server and confirms with "Add and attach"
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
The composer SHALL show each server attached to the open session as a chip with its name, a remove control and its state: pending, connecting, connected with its tool count, skipped with the agent's reason, disconnected, or secrets unavailable. The state of an applied server SHALL be the one the agent reports for the session. The app SHALL ask the agent for it when a session is opened, also while a change waits, and once after a new session was started. A skipped or disconnected chip SHALL offer a retry that sends the session's list again.

#### Scenario: Connected server chip
- **WHEN** a resume attaching `docs` succeeds and the agent reports `docs` connected with 4 tools
- **THEN** the `docs` chip shows it is connected with 4 tools

#### Scenario: Session started with a server
- **WHEN** the user starts a session with `docs` checked on the start page
- **THEN** the `docs` chip shows the state the agent reports while the first turn runs

#### Scenario: Session opened again while a change waits
- **WHEN** a change of the session's servers waits, and the user goes to another session and back
- **THEN** the chips of the applied servers show the state the agent reports, and the waiting change stands

#### Scenario: Skipped server chip
- **WHEN** a resume attaching `docs` succeeds and the agent reports `docs` skipped because it failed to connect
- **THEN** the `docs` chip shows that it is unavailable, with the agent's error text

#### Scenario: Retry a skipped server
- **WHEN** the `docs` chip shows that it is unavailable and the user chooses its retry
- **THEN** the app sends `session/resume` with the session's unchanged list and the chip shows the state the agent reports afterwards

### Requirement: The app shows what the agent reports after a change
After every answer to a `session/resume` that carries a server change, success or error, the app SHALL read the session's servers from the agent and show those as attached. WHEN the agent rejected the change, THEN the app SHALL also show the agent's error. IF the session's servers cannot be read after the agent rejected the change, THEN the app SHALL show the selection from before the change.

#### Scenario: Rejected change
- **WHEN** the agent rejects the resume that attaches `docs` and reports no `docs` for the session
- **THEN** `docs` is shown as not attached, the composer's servers button shows a problem and the "MCP servers" dialog shows `docs` with the agent's error and offers to try the change again

#### Scenario: Answer lost but change applied
- **WHEN** the connection drops before the answer to a resume attaching `docs` arrives, and after reconnecting the agent reports `docs` connected for the session
- **THEN** `docs` is shown as attached and connected

#### Scenario: Servers unreadable after a rejected change
- **WHEN** the agent rejects the resume that attaches `search` and the session's servers cannot be read
- **THEN** the selection from before the change is shown, with the agent's error

### Requirement: An accepted change waits for the agent's servers
IF the session's servers cannot be read after an answer that did not reject the change, THEN the app SHALL keep the change unsettled and read them again later, and SHALL NOT save the selection from before over it. After five failed reads, or when the agent does not know the method, the app SHALL show the sent selection with the servers' state as unknown. A read answered after a newer read of the same session started SHALL NOT settle the change; the app SHALL read again.

#### Scenario: Servers unreadable after an accepted change
- **WHEN** the agent accepts the resume that attaches `search` and the session's servers cannot be read
- **THEN** the change stays unsettled, the selection from before is not saved over it, and the app reads the servers again until it can show what the agent reports

#### Scenario: Overtaken read
- **WHEN** after the resume attaching `docs` is accepted, the change's read of the session's servers is still running when another read starts, and the first read answers without `docs`
- **THEN** that answer does not settle the change; the app reads again and shows what the newest read reports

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
WHEN a `session/load` of a session that has attached servers succeeds, THEN the app SHALL read the session's servers from the agent and then send `session/resume` with the same list, held until the session is idle like any other change, so that a session which was already running uses them. WHEN the session has no attached servers, THEN the app SHALL NOT send that resume.

#### Scenario: Session was already running
- **WHEN** `docs` is attached to a session that is already running on the agent without it, and the user opens the session
- **THEN** after the `session/load` answer the app reads the session's servers, then sends `session/resume` with `docs`, and the `docs` chip shows the state the agent reports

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

### Requirement: Removing another client's servers waits for the user
The app SHALL NOT send a change that would remove servers another client attached, judged against the servers the agent reports right before the request, until the user confirms removing them. This SHALL hold for a change the user just made, one that waited for a turn to end, and the resend after a `session/load`. A confirmation SHALL cover only the servers it named. While a change is held, the composer's servers button SHALL show a problem, and the "MCP servers" dialog SHALL show the change with those servers and a choice to remove them or to discard the change, and nothing else. Closing the dialog SHALL NOT answer it.

#### Scenario: Another client attaches while a change waits
- **WHEN** the user checks `docs` during a turn, and before the turn ends the agent reports `search` attached by another client
- **THEN** when the turn ends no `session/resume` is sent, the servers button shows a problem and the "MCP servers" dialog asks about `search`; after the user chooses to remove it, the app sends `session/resume` with `mcpServers` containing only `docs`

#### Scenario: Reopened session with a shared server
- **WHEN** `docs` is attached to a session in this app, the agent reports `search` attached by another client, and the user opens the session
- **THEN** the app sends no `session/resume` until the user answers; discarding the change sends nothing

### Requirement: Editing a saved server updates the sessions that use it
WHEN the user saves a change to the settings of a saved server that is attached to an open session, THEN the app SHALL send that session's list again with the new settings, held until the session is idle like any other change. Sessions that are not open SHALL get the new settings the next time they are opened.

#### Scenario: Edit an attached server
- **WHEN** `api` is attached to the idle open session and the user saves a new header value for `api`
- **THEN** the app sends `session/resume` for that session with `api` carrying the new header value

### Requirement: The start page attaches servers to the new session
The start page composer's `+` menu SHALL offer the same saved servers and the same "Add MCP server…" picker (which also lists the connectors), where choosing a server selects it for the next session. The servers checked there SHALL be sent in `mcpServers` of `session/new` and SHALL become the new session's attached servers.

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
