# Spec Delta

## MODIFIED Requirements

### Requirement: Action commands in the conversation
A command reply SHALL be drawn as a command row: a command icon, `/name` and its arguments in a monospace face, no prompt bubble, aligned with the agent's column. The reply text SHALL be drawn under the row as command output, not as an assistant reply. A `/worktree` reply SHALL be shown as its `desktop-worktree-replies` card. Other output that is a JSON object or array SHALL be shown indented with JSON colours. A reply with an error code SHALL mark the row as failed.

#### Scenario: Worktree list and its output
- **WHEN** the user sends `/worktree list` and the agent answers with the list
- **THEN** the conversation shows a command row `/worktree list` with the list under it as a table of workspaces, and neither a prompt bubble nor an assistant reply

#### Scenario: Refused command
- **WHEN** the user sends `/worktree archive` and the agent refuses it with the code `owner_active`
- **THEN** the command row is marked as failed and the refusal message is shown under it

#### Scenario: Reply stored by the agent survives a reload
- **GIVEN** a session in which `/worktree publish` was run
- **WHEN** the user reopens the session
- **THEN** the command row and its output are shown as they were live

#### Scenario: Reply the agent does not store is gone after a reload
- **GIVEN** a session in which `/worktree list` was run
- **WHEN** the user reopens the session
- **THEN** no row is shown for that command

#### Scenario: Compact on an empty conversation
- **WHEN** the user runs `/compact` in a session with no messages and the agent replies that there is nothing to compact
- **THEN** the conversation shows a command row `/compact` with that reply under it

#### Scenario: JSON reply of another command is coloured
- **GIVEN** an action command other than `/worktree` whose reply text is the JSON object `{"done": true}`
- **WHEN** the conversation shows the reply
- **THEN** it is shown indented with JSON colours under the command row
