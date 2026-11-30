# Spec Delta

## Purpose

Defines how QueryMT Desktop shows the tools the agent can actually use in the open session, where they come from, which tools are left out and why, and how the user turns single tools of the session off and on.

## ADDED Requirements

### Requirement: Users can open the session's tool list
QueryMT Desktop SHALL offer a "Tools" view for the open session, reachable from the composer's `+` menu and from the command palette, that shows the agent's effective tool inventory for that session. The view SHALL be offered only when the session's agent lists `querymt/session/tools` in its capabilities, and SHALL NOT be offered for sessions hosted on another node.

#### Scenario: Open the tools view
- **WHEN** the user chooses "Show tools" in the `+` menu of an open session
- **THEN** the app calls `querymt/session/tools` for that session and shows the result

#### Scenario: Agent without inventory
- **WHEN** the session's agent does not list `querymt/session/tools`
- **THEN** neither the `+` menu nor the command palette offers the tools view

#### Scenario: Tools view for a session on another node
- **WHEN** the open session is hosted on another node
- **THEN** neither the `+` menu nor the command palette offers the tools view

### Requirement: Tools are grouped by source
The view SHALL group offered tools by source: built-in, provider, and one group per MCP server, with the server's origin (agent or attached) and the number of its offered tools in the group header. Each tool SHALL be one line with its name; its description SHALL be shown in a tooltip when the pointer rests on the tool, not in the list. Skipped and disconnected MCP servers SHALL be listed with their state and reason, and no tools.

#### Scenario: Groups with counts
- **WHEN** the inventory offers 12 built-in tools and 3 tools from attached server `docs`
- **THEN** the view shows a built-in group with 12 tools and a `docs` group marked as attached with 3 tools

#### Scenario: Description on hover
- **WHEN** the inventory offers `search` from `docs` with the description "Search the docs"
- **THEN** the `search` row shows only its name, and resting the pointer on it shows "Search the docs" in a tooltip

#### Scenario: Skipped server in the list
- **WHEN** the inventory reports agent-configured server `linear` skipped for missing login
- **THEN** the view shows `linear` with "needs sign-in" and no tools

#### Scenario: Disconnected server in the list
- **WHEN** the inventory reports attached server `docs` as disconnected
- **THEN** the view shows `docs` as disconnected and no tools

### Requirement: Left-out tools are shown with the reason
The view SHALL show the tools the session does not offer in a separate section, collapsed by default, with the reason for each: denied by the tool settings, or hidden by another tool of the same name (naming that source).

#### Scenario: Denied tools of an attached server
- **WHEN** the agent's tool policy excludes MCP tools and server `docs` is attached
- **THEN** the left-out section lists the tools of `docs` as denied by the tool settings, and the `docs` group shows 0 offered tools

#### Scenario: Tool hidden by another server
- **WHEN** the inventory lists `search` from attached server `docs` as shadowed by agent server `fs`
- **THEN** the left-out section lists `search` from `docs` as hidden by the tool of the same name from `fs`

### Requirement: Users turn tools of the session off and on
WHEN the session's agent supports turning tools off, the view SHALL show an on/off switch on every offered tool and on every tool the user turned off. A tool the user turned off SHALL stay in its group with its switch off, and the group's count SHALL count offered tools only. Switching SHALL ask the agent to turn the tool off or on for this session, and the view SHALL show the result from the inventory the agent reports afterwards.

#### Scenario: Turn a tool off
- **WHEN** `search` from `docs` is offered and the user turns its switch off
- **THEN** the app asks the agent to turn off `search` from `docs` for the session, and after the reload `search` stays in the `docs` group with its switch off and the group counts one tool fewer

#### Scenario: Turn it on again
- **WHEN** the user turned off `search` from `docs` and turns its switch on
- **THEN** the app asks the agent to turn it on, and after the reload `search` is offered again

#### Scenario: Switch failure
- **WHEN** the agent rejects turning off a tool
- **THEN** the switch returns to its previous position and the view shows the agent's error

### Requirement: Users turn a whole MCP server of the session off and on
WHEN the session's agent supports turning tools off, every MCP server group SHALL have an on/off switch in its header, for servers of the agent and servers attached by a client alike. Turning it off SHALL ask the agent to turn off the whole server for this session; the group SHALL stay, say that the server is turned off, and count no offered tools. A server of the session's profile cannot be detached, so this switch is the way to turn it off; the `+` menu does not list it.

#### Scenario: Turn off a server of the profile
- **WHEN** the session's profile provides `linear` and the user turns off the `linear` group's switch
- **THEN** the app asks the agent to turn off server `linear` for the session, and after the reload the `linear` group says it is turned off

### Requirement: Tool switches appear only where they work
Tools left out because the tool settings deny them or another tool hides them SHALL have no switch. The switches SHALL be disabled, with the reason, for read-only sessions and while the agent is disconnected, and SHALL be absent when the agent does not support turning tools off.

#### Scenario: Denied tool has no switch
- **WHEN** the tool settings deny `delete` from `docs`
- **THEN** `delete` is listed under "Not available" as denied by the tool settings, without a switch

#### Scenario: Agent without tool switching
- **WHEN** the session's agent does not support turning tools off
- **THEN** the view shows no switches

#### Scenario: Read-only session
- **WHEN** the open session is read-only
- **THEN** the switches are shown disabled, with the reason

### Requirement: The tool list follows changes
WHILE the tools view is open, the app SHALL load the inventory again when it receives `querymt/session/toolsChanged` for that session and after a change of the session's attached servers is applied.

#### Scenario: Server attached while the view is open
- **WHEN** the tools view is open and a resume attaching `docs` succeeds
- **THEN** the view shows the `docs` group without the user reopening it

#### Scenario: Load failure
- **WHEN** `querymt/session/tools` fails
- **THEN** the view shows the error and a retry button instead of an empty list
