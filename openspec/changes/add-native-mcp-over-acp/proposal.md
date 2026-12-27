# Proposal

## Why

A connected ACP client can already name MCP servers, but cannot serve its own ordinary tools on the channel it already has. The [stateless MCP-over-ACP draft](https://agentclientprotocol.com/rfds/mcp-over-acp.md) gives QueryMT a way to call that client without launching a helper or exposing another endpoint.

## What Changes

- **BREAKING (ACP and tool behavior)** is the required classification (`openspec/config.yaml:46`). The draft binding is additive and opt-in; no break is identified for existing clients. On supported ACP v1 connections, advertise `agentCapabilities.mcpCapabilities.acp`, accept `type: "acp"` declarations and call the supplying client using `mcp/message` targeting MCP 2026-07-28 only. Keep configured and client-supplied stdio and HTTP MCP working alongside these tools. No ACP version migration.
- Discover and list during setup, then invoke through the normal session inventory, policy, approvals and result paths. Isolate attribution, progress, cancellation, errors, caches and teardown by supplying connection and operation. Keep the existing unsupported-input failure for `input_required`, including state-only results. Never retry or echo state.
- **Separate QueryMT extension:** let a second connected ACP client add or remove only its own native offering on a running idle local session. Stock `qmtcode` uses existing ACP trust (decision 0017), without new authentication or a custom host. Advertise the pair separately from the draft; do not make a provider an interaction owner or change the shared `session/resume` replacement contract. A draft-only client needs neither method.

## Non-goals

No MCP process, HTTP adapter, listener, per-tool RPC, new user interface or client-specific protocol. No provider SDK, proxy chain, legacy MCP handshake, remote forwarding, implicit child inheritance or persistent registrations. Defer native subscriptions, skills, resources, prompts, all multi-round-trip input continuation and optional task/app extensions.

## Capabilities

### New Capabilities

- `mcp-over-acp`: agent-side stateless transport, correlation, attribution, error domains, operation limits and cleanup.

### Modified Capabilities

- `session-mcp-servers`: add connection-bound setup and independent provider attachment rules, using the path introduced in the active `attach-session-mcp-servers` delta.
- `session-tool-inventory`: add native route identity, visibility and revocation rules at the path introduced by that same change.
- `mcp-server-connection`: define native discovery and cache isolation; scope existing skill discovery to transports implementing it.
- `mcp-tool-invocation`: add native result handling and transport-specific cancellation while preserving approvals, elicitation and existing MCP input rejection.

## Impact

- Build on the session replacement and inventory code already on `dev`. Neither predecessor archival, its Windows credential-store check nor upstream stabilization blocks implementation. Reconcile overlapping deltas before spec integration or archive.
- `querymt-agent-acp` (SDK stdio, shared dispatch, extension), `querymt-agent` (WebSocket and embedded connections; dashboard-server and remote composition), `querymt-agent-kernel` (session, MCP and tool execution), `querymt` (`mcp` conversion helpers). Use existing workspace ACP `unstable` features and locked dependencies; no new Cargo feature. Exercise `querymt-agent-mesh` and `querymt-agent-delegation` boundaries.
- Rust: additive connection-aware entry points, kernel port and shared conversion helpers. Preserve source compatibility for existing dispatch literals, concrete MCP adapter collections, accessors and facade entry points without shims. If impossible, stop for separate review before changing any public contract. ACP adds the draft shapes plus `_querymt/session/attachMcpProvider` and `_querymt/session/detachMcpProvider` on the wire, listed without the leading underscore in `methods`, not a new typeshare flag. `session_configured` can report transport `acp` by name only.
- No TOML/JSON configuration, hook or middleware contract, model-provider wire, Extism ABI, database schema, Python binding or typeshare shape change. Document under Unreleased during implementation. `querymt-gpui` follow-up: distinguish independent offerings from replaceable entries if adding provider management; no UI required for this protocol.
