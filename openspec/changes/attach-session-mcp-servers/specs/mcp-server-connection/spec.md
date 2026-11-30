# Spec Delta

## MODIFIED Requirements

### Requirement: OAuth applies only to agent-configured servers
The system SHALL apply OAuth to a session's MCP server only when the session's agent configuration, or else any profile of the agent, declares an OAuth HTTP server with the same name and URL, and SHALL take the OAuth settings from that declaration. A request with a client-supplied server that requests OAuth without such a match SHALL fail with an error naming the server. A client-supplied server overriding an agent-configured OAuth server with another URL SHALL connect without OAuth credentials.

#### Scenario: Client-supplied server requests OAuth
- **WHEN** an ACP client supplies an HTTP MCP server `other` with OAuth settings that is not declared in the agent configuration
- **THEN** the request fails with an error stating that OAuth MCP servers must be declared in the agent configuration, naming `other`

#### Scenario: Server declared by another profile
- **WHEN** profile `work` declares OAuth server `linear` with URL `https://mcp.linear.app/mcp`, a session of profile `default` does not, and an ACP client attaches `linear` with that URL and OAuth to the session
- **THEN** the server connects with the OAuth settings of `work`'s declaration and the stored `linear` login

#### Scenario: Override with a different URL
- **WHEN** an ACP client supplies a server named `linear` with a URL different from the agent-configured OAuth server `linear`
- **THEN** the server connects without the stored `linear` credentials

### Requirement: MCP servers needing authorization are skipped and reported
When an OAuth-configured MCP server has no usable credentials at connect time, or its authorization cannot be checked (for example the authorization server is unreachable), the system SHALL skip that server and SHALL continue the session with the remaining servers. How a skipped server is reported is stated in "Servers skipped for authorization are reported". Other connection failures of servers that are not client-supplied SHALL keep failing session setup.

#### Scenario: Authorization cannot be checked
- **WHEN** a session starts with an OAuth-configured server whose authorization server cannot be reached, and a second working server
- **THEN** the session starts with tools from the second server only

#### Scenario: No credentials yet
- **WHEN** a session starts with an OAuth-configured MCP server named `linear` and no stored credentials, and a second working server
- **THEN** the session starts with tools from the second server only

#### Scenario: Other connection failure
- **WHEN** a session starts with an agent-configured non-OAuth MCP server that fails to connect
- **THEN** session setup fails as before

### Requirement: MCP server settings are validated wherever servers come from
The system SHALL validate MCP server settings both when loading configuration files and when an ACP client supplies servers, before any of them is connected. It SHALL reject, with an error naming the server: an empty socket path or a bare `@`; a socket path combined with OAuth; and OAuth combined with a static `Authorization` header. A request carrying an invalid client-supplied server SHALL fail; that server SHALL NOT be skipped.

#### Scenario: Invalid combination in a config file
- **WHEN** a configuration file declares an HTTP MCP server with both `socket_path` and OAuth
- **THEN** loading the configuration fails with an error naming the server

#### Scenario: Invalid client-supplied server
- **WHEN** an ACP client creates a session with an HTTP MCP server that has an empty socket path
- **THEN** the request fails with an error naming that server, no session is created, and the agent does not crash

## ADDED Requirements

### Requirement: Servers skipped for authorization are reported
For each MCP server skipped because it needs authorization, the system SHALL report the server and its auth provider id, and, when its authorization could not be checked, the error text: through a notification for the session and in the `_meta` of the session creation, load or resume response. The failure SHALL be logged, and the auth status of that provider SHALL report that login is required.

#### Scenario: Unreachable authorization server is reported
- **WHEN** a session starts with an OAuth-configured server whose authorization server cannot be reached
- **THEN** the notification and the response `_meta` name the server and carry the error text

#### Scenario: Missing login is reported
- **WHEN** a session starts with an OAuth-configured MCP server named `linear` and no stored credentials
- **THEN** clients receive a notification that `linear` requires authorization via provider `mcp:linear`
- **AND** the auth status for provider `mcp:linear` reports that login is required

### Requirement: Disagreeing OAuth declarations of profiles are not used
WHEN several profiles of the agent declare an OAuth MCP server of one name with different URLs or OAuth settings, and the session's configuration does not declare it, THEN the system SHALL NOT apply OAuth from any of those declarations.

#### Scenario: Profiles disagree
- **WHEN** profiles `work` and `home` declare OAuth server `linear` with different URLs and an ACP client attaches `linear` with OAuth to a session whose configuration does not declare it
- **THEN** the request fails with an error naming `linear`

### Requirement: The auth status reports the URL of OAuth MCP servers
The auth status entry of an OAuth MCP server (`mcp:<server>`) SHALL carry the URL of its declaration in `mcp_url`, so that a client can attach the server to a session, the ids of the profiles that declare it in `mcp_profiles` (left out when none does), and `mcp_agent_config: true` when the agent configuration declares it (left out otherwise). Entries of model providers SHALL NOT carry these fields.

#### Scenario: Connector URL
- **WHEN** a client reads `_querymt/auth/status` and a profile declares OAuth server `linear` with URL `https://mcp.linear.app/mcp`
- **THEN** the `mcp:linear` entry has `mcp_url` `https://mcp.linear.app/mcp`

#### Scenario: Declaring profiles
- **WHEN** profiles `alpha` and `gamma` declare OAuth server `shared` and profile `beta` does not
- **THEN** the `mcp:shared` entry has `mcp_profiles` `["alpha", "gamma"]` and no `mcp_agent_config`

### Requirement: Client-supplied servers that fail to connect are skipped
WHEN an MCP server supplied by an ACP client passes validation but fails to connect (its process does not start, the connection or handshake fails, or its tool listing fails), THEN the system SHALL skip it, continue the session with the remaining servers, log the failure, and report the server with the error text the same way as servers needing authorization.

#### Scenario: Client-supplied server fails to connect
- **WHEN** a client creates a session with a stdio server `broken` whose command exits immediately, and a second working server
- **THEN** the session starts with tools from the second server only
- **AND** the notification and the response `_meta` name `broken` and carry the error text

### Requirement: Client-supplied servers have a connect time limit
A client-supplied MCP server that has not finished connecting and listing its tools within 60 seconds SHALL be treated as failed to connect: the system SHALL stop the attempt, including a server process it started, SHALL skip the server with an error stating the time limit, and SHALL continue. The limit SHALL NOT apply to servers that are not client-supplied.

#### Scenario: Client-supplied server never answers
- **WHEN** a client creates a session with a stdio server `silent` that starts but never answers the handshake
- **THEN** after 60 seconds the session starts without `silent`, its process is stopped, and `silent` is reported as skipped with an error stating the time limit

### Requirement: Skipped servers state why they were skipped
Every skipped MCP server reported in a session response `_meta` or in the `querymt/session/mcpAuthRequired` notification SHALL carry a `kind`: `auth_required` (no usable credentials), `auth_unavailable` (authorization could not be checked), `connect_failed` (a client-supplied server failed to connect) or `unsupported_remote` (requested for a session hosted on another node). A payload without `kind` SHALL be read as `auth_required`.

#### Scenario: Kinds of skipped servers
- **WHEN** a session starts with OAuth server `linear` without credentials, OAuth server `jira` whose authorization server is unreachable, and client-supplied server `broken` that fails to connect
- **THEN** the response `_meta` reports `linear` with kind `auth_required`, `jira` with kind `auth_unavailable` and `broken` with kind `connect_failed`

#### Scenario: Payload without kind
- **WHEN** a client reads a skipped-server entry that has no `kind` field
- **THEN** it is treated as `auth_required`

### Requirement: Resume responses report the session's skipped servers
The `session/resume` response for a session running on this agent SHALL list every MCP server the session currently skips in `_meta.querymt.skippedMcpServers`, whether or not the request changed the servers. WHEN no server is skipped, THEN the response SHALL list none.

#### Scenario: Resume reports a failing added server
- **WHEN** a client resumes a running idle session with an added server `broken` that fails to connect
- **THEN** the resume succeeds and its `_meta` reports `broken` with kind `connect_failed`

#### Scenario: Resume without a change still reports skipped servers
- **WHEN** a running session skips agent-configured server `linear` for a missing login and a client resumes it with an unchanged list
- **THEN** the response `_meta` reports `linear` with kind `auth_required`

### Requirement: Session events do not carry MCP server secrets
The `session_configured` event SHALL describe each MCP server with its name, transport, command (stdio), URL reduced to scheme, host, port and path (HTTP), and the names of its environment variables (`env_names`) and headers (`header_names`). It SHALL NOT contain environment variable values, header values, stdio arguments, or the query, fragment or credentials of a URL. This SHALL hold for agent-provided and client-supplied servers.

#### Scenario: Stdio server in the session event
- **WHEN** a session starts with stdio server `api` that has argument `--token=abc123` and environment variable `API_KEY=secret123`
- **THEN** the stored `session_configured` event lists `api` with `env_names` containing `API_KEY`, and contains neither `abc123` nor `secret123`

#### Scenario: HTTP server in the session event
- **WHEN** a session starts with HTTP server `docs` at `https://mcp.example.com/mcp?key=abc123` with header `Authorization: Bearer token123`
- **THEN** the stored `session_configured` event lists `docs` with URL `https://mcp.example.com/mcp` and `header_names` containing `Authorization`, and contains neither `abc123` nor `token123`

#### Scenario: Event stored before this change
- **WHEN** a session whose stored `session_configured` event still has `env`, `headers` and `args` is loaded
- **THEN** the session loads and its history is read without an error

### Requirement: Reported connection errors do not carry secrets
The error text of a skipped client-supplied server, in session responses, notifications, the tool inventory and logs, SHALL NOT contain the query, fragment or credentials of the server's URL, nor any of its environment variable values or header values that is 8 characters or longer.

#### Scenario: Failing stdio server with a secret environment value
- **WHEN** a client-supplied stdio server with environment variable `API_KEY=secret123` fails to connect
- **THEN** the reported and logged error text does not contain `secret123`

#### Scenario: Failing HTTP server with a key in the URL
- **WHEN** a client-supplied HTTP server at `http://127.0.0.1:1/mcp?key=abc123` fails to connect
- **THEN** the reported and logged error text does not contain `abc123`
