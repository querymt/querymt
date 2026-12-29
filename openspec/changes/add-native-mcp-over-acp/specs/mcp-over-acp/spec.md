# Spec Delta

## Purpose

Let a connected ACP client serve MCP tools over the same duplex connection as its ACP traffic, without opening a second channel.

## ADDED Requirements

### Requirement: Advertise a usable binding per connection
QueryMT SHALL return `agentCapabilities.mcpCapabilities.acp: true` at ACP v1 initialization only on connections supporting native declarations, outbound requests, inbound responses and scoped notifications with bounded cleanup. False or absent means unavailable. Support SHALL NOT depend on QueryMT extensions or imply optional MCP features, guaranteed cancellation or session access.

#### Scenario: Duplex transports agree
- **WHEN** ordinary trusted clients connect to stock `qmtcode` over SDK stdio or WebSocket without authentication, or an embedded JSON client connects, and each declares native tools at setup without QueryMT extensions
- **THEN** each sees the v1 flag and can complete setup and a policy-permitted tool invocation on that channel alone, without a mesh-owner check or additional authentication

#### Scenario: No return route
- **WHEN** a request-only endpoint or an invocation without connection context receives a native declaration
- **THEN** it has not advertised native support and rejects the declaration before any connection or session change

#### Scenario: Existing MCP clients coexist
- **WHEN** an authorized client supplies stdio and HTTP servers alongside a native server or alone
- **THEN** the stdio and HTTP tools retain their connection, authentication, policy, routing and relative shadow order and only the native server receives `mcp/message`
- **AND** each approved call runs on its offered server regardless of discovery completion order

### Requirement: Preserve Rust source compatibility
Existing Rust consumers SHALL compile unchanged without compatibility shims. Native support SHALL NOT change public dispatch literals, concrete MCP adapter collection or accessor types, or existing entry point signatures.

#### Scenario: Existing Rust consumers compile unchanged
- **WHEN** downstream callers rebuild unchanged code constructing dispatch, snapshot and publication literals and reading typed tool collections and borrowed server slices
- **THEN** those callers compile with the same public imports, field types and signatures without new arguments, fields or conversions

### Requirement: Independent MCP requests
QueryMT SHALL send one agent-to-client ACP `mcp/message` request per operation, with a hop-local outer `id` and flattened string `serverId`, `requestId` and `method` in its parameters. A fresh opaque logical `requestId` is the inner MCP JSON-RPC ID. QueryMT MUST NOT use an MCP session, initialize, initialized, connect, disconnect or provider-originated request exchange.

#### Scenario: Concurrent operations cross on the wire
- **WHEN** two calls with identical arguments are active and replies arrive in reverse order with hop IDs different from the logical IDs
- **THEN** each result reaches only its caller via its outer ID on the supplying connection; neither inner ID was reused or derived from the tool call

#### Scenario: Provider sends a reverse request
- **WHEN** the provider sends an ID-bearing `mcp/message` to the agent
- **THEN** it is rejected as a wrong-direction request without invoking any tool, answering an interaction or affecting outstanding operations

### Requirement: Rebuild request context
Every inner `params` SHALL be an object with `_meta` containing `io.modelcontextprotocol/protocolVersion: "2026-07-28"`, `io.modelcontextprotocol/clientCapabilities: {}` without input-request capabilities and `io.modelcontextprotocol/clientInfo` with QueryMT name and version. ACP envelope `_meta` SHALL remain separate from inner metadata. No other MCP revision SHALL be used.

#### Scenario: No inherited metadata
- **WHEN** discovery, paginated listing and calls interleave on one connection
- **THEN** each carries all three fields independently, without a second JSON-RPC wrapper, positional arguments, stale capabilities, unrelated client metadata or credentials

### Requirement: Attribute only declared active work
QueryMT SHALL send the actual `session/update` session ID when known and active on the provider connection and the registration was in that session's latest successful setup there. It SHALL include the reported tool call ID when known with that session, preferring to send its update first. It MUST NOT guess IDs, send `toolCallId` alone, or treat attribution as authority or cancellation.

#### Scenario: Activation orders attribution
- **WHEN** discovery and listing run before a setup response and a reported tool call runs after the successful response on that connection
- **THEN** setup requests carry neither ID and the call carries the session and tool call IDs of its update even if update delivery races the call

#### Scenario: Most recent setup omits the registration
- **WHEN** a running session load on the supplying connection omits an earlier server without changing the inventory
- **THEN** subsequent requests to it omit both IDs, and a provider rejection fails the request without trying another session or fabricating attribution

### Requirement: Decode the ACP outcome before interpreting MCP
A successful outer reply SHALL carry one inner outcome. QueryMT SHALL prefer `result` by presence, including null, over `error`; otherwise require an error object with integer code and string message. Preserve opaque inner fields and missing versus null data. Ignore unknown carrier fields and absent, null or non-object carrier `_meta`. Invalid carriers and invalid method results SHALL fail only that operation.

#### Scenario: Carrier presence survives decoding
- **WHEN** a reply contains both `result: null` and an error, a reply contains neither, or an error lacks a code
- **THEN** the first selects null and fails tool result validation rather than using the error; the others fail carrier validation without a retry

#### Scenario: Inner errors remain MCP errors
- **WHEN** the outer result carries an inner `-32000`, `-32602`, `-32021` or `-32022` error with extension fields and optional data
- **THEN** the MCP outcome retains its code and fields including explicit null or omitted data and any supported and requested versions; no ACP login, fallback or replay occurs

### Requirement: Distinguish binding failures
On `mcp/message` QueryMT SHALL distinguish outer `-32602` (invalid envelope, duplicate active ID or rejected attribution), `-32800` (cancelled), `-32004` (overloaded), `-32002` (unavailable registration) and `-32603` (backend or transport failure) from MCP errors, local failures and tool results. It SHALL NOT emit superseded binding codes or treat capacity errors as authentication.

#### Scenario: Outer codes cannot cross domains
- **WHEN** a provider returns each binding error or an unknown outer code including `-33000`, `-33001` or `-33002`
- **THEN** the failure stays outer with its original code, no automatic retry or login occurs, and only the current registration-unavailable code retires that registration

### Requirement: Scope notifications to an active request
Only ID-less provider `mcp/message` notifications with matching connection, string server and logical request IDs, string method and valid inner parameters SHALL reach the active operation. Inner parameters can be absent, null or an object at the envelope level, never an array. Notifications SHALL NOT require attribution or receive replies. Unsupported, malformed, unknown and late notifications SHALL NOT affect any other work.

#### Scenario: Interleaved progress stays local
- **WHEN** two clients reuse a server ID and send progress interleaved with wrong tokens, wrong logical IDs, malformed notifications and traffic after completion
- **THEN** only matching live `notifications/progress` with the original active token and increasing progress affect their tool; no notification gets a response

### Requirement: Bound work through cleanup
QueryMT SHALL bound MCP-over-ACP message and decoded sizes, queues, active work, registrations and waits, without imposing new limits on ordinary ACP. Budgets SHALL account for deferred, serializing and unread data until released. Cancellation, shutdown and unrelated dispatch SHALL remain responsive. Operations that cannot safely continue SHALL fail explicitly. Local terminal delivery SHALL occur once, independently of supervised cleanup.

#### Scenario: Saturated consumer releases capacity
- **WHEN** a slow reader holds responses while more operations and oversized messages arrive
- **THEN** admission stays bounded, excess work fails without starting later, cancellation and sibling dispatch remain live, and capacity returns only as retained resources are released

#### Scenario: Disconnect interrupts pending work
- **WHEN** the connection ends during setup or execution with a peer that never replies
- **THEN** its waits terminate without waiting for that peer, owned work is cancelled and joined under a deadline, late replies cannot complete new work and other connections remain usable
