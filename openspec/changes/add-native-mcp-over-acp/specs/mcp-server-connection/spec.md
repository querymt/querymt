# Spec Delta

## ADDED Requirements

### Requirement: Discover native tools without a handshake
For an admitted native offering QueryMT SHALL use `server/discover`, check support for 2026-07-28 and list only when `capabilities.tools` is present. Follow opaque `nextCursor` values with independent `tools/list` requests until complete. Validate the whole bounded catalog before publication. Discovery is a catalog policy, not a wire prerequisite for `tools/call`.

#### Scenario: Paginated tools become available together
- **WHEN** discovery offers tools and the second list page contains a tool with nested schema properties
- **THEN** QueryMT offers both pages together, preserves names, descriptions and schemas, and can call that tool directly without hidden discovery or listing per call

#### Scenario: No tools capability
- **WHEN** discovery supports the revision but offers only other capabilities
- **THEN** QueryMT publishes no tools and sends no list, subscription, task or extension requests

#### Scenario: Unusable catalog is isolated
- **WHEN** an ordinary native setup encounters an unsupported revision, cyclic cursor, duplicate tool, invalid schema, failed page or the 60 second client-server connection deadline
- **THEN** it publishes no partial catalog, reports the named server as `connect_failed` in setup metadata and the skipped-server notification, and continues with healthy servers without downgrade

### Requirement: Scope native catalog reuse
QueryMT SHALL retain `ttlMs` and `cacheScope` for complete discovery and list pages. Reuse only fresh entries matching supplying connection, registration, actor incarnation, reference generation, policy context, method, version, capabilities and result-affecting parameters including cursor. Treat absent, invalid or nonpositive freshness as stale. Never cache calls or failures. Invalidate on route loss or policy change.

#### Scenario: Private pages never cross callers
- **WHEN** a private page is requested again while fresh, then with another cursor, session, attachment generation or supplying connection, or after expiry
- **THEN** only the identical fresh lookup reuses the page; a new lookup fetches in its own scope and cannot expose the previous private catalog

#### Scenario: Unsolicited refresh is ignored
- **WHEN** an unrequested list-change notification arrives during an ordinary call
- **THEN** it cannot replace the catalog or redirect that call; a subsequent stale catalog read refreshes the offering independently

## MODIFIED Requirements

### Requirement: Skills are listed from servers that declare the skills extension
WHEN an MCP server connected to a session over a transport supporting skills declares the skills extension and its name contains no `.`, THEN the system SHALL list all of its skills during connection, following pagination. WHEN a server does not declare the extension or uses native MCP-over-ACP, THEN the system SHALL NOT send it any skills request. This SHALL apply to servers from agent configuration, `.agents/mcp.json`, ACP clients and preconnected peers.

#### Scenario: Server declares skills
- **WHEN** a session connects to a server on a skills-capable transport whose capabilities declare `io.modelcontextprotocol/skills`
- **THEN** the server's skills are listed and become available to that session's skill tool

#### Scenario: Server without the extension
- **WHEN** a session connects to a server that does not declare the skills extension
- **THEN** no `skills/list` request is sent to it and its tools are available as before

#### Scenario: Client-supplied server
- **WHEN** an ACP client supplies an HTTP or stdio MCP server that declares the skills extension for a new session
- **THEN** that server's skills are available in that session only

#### Scenario: Native skills are not negotiated
- **WHEN** a native server advertises both tools and skills
- **THEN** its tools can be used without advertising skills support, listing skills or exposing a skill from it
