# Proposal

## Why

`attach-session-mcp-servers` lets clients read a session's effective tools (`querymt/session/tools`) and attach MCP servers to a running session. Users also want to turn single tools, or all tools of one MCP server, off for a session without changing the agent's tool settings. Among these are servers of the session's profile, which cannot be detached. The wire mechanism was decided in that change (its design D12, option A), but the work was split out so the inventory and attach work could ship first.

## What Changes

- **New `querymt/session/setToolEnabled` extension method** (`tool` or `server`, `enabled`) that turns a built-in, provider or MCP tool, or every tool of one MCP server, off or on for the session. A turned-off server stays connected; its tools and skills are not offered.
- The set of turned-off tools belongs to the session, is the same for all its clients, survives unloading and agent restarts, and does not change the agent's tool settings.
- **Inventory additions (additive):** the left-out reason `disabled`, and `disabled` on server rows. A turned-off tool still claims its name.
- `querymt/session/toolsChanged` is also sent after a tool is turned off or on.
- The agent lists `querymt/session/setToolEnabled` in `querymt/capabilities`.
- **QueryMT Desktop:** a switch on each offered or turned-off tool, and one in each MCP server group header, in the session tools view.

## Capabilities

### Modified Capabilities

- `session-tool-inventory`: turning tools and whole servers of a session off and on.
- `desktop-session-tools`: the per-tool and per-server switches.

## Impact

- Agent: `ToolConfig.disabled`, `tool_inventory`, `is_mcp_server_visible`, the session store, the extension method handler and capabilities (see the design D12 of `attach-session-mcp-servers`).
- Desktop: the tools sheet (`ui/session_tools.rs`).
- Protocol: a new method; the new inventory fields are additive.
- Ordering: the deltas modify the `session-tool-inventory` and `desktop-session-tools` specs that `attach-session-mcp-servers` adds, so archive that change first.
