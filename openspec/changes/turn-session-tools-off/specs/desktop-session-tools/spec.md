# Spec Delta

## ADDED Requirements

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
