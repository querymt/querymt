# Spec Delta

## MODIFIED Requirements

### Requirement: Palette groups follow the best match
While the command palette has a search, its groups SHALL be ordered by the best match each contains, best first, so the first row is the best match of the whole palette. Groups whose best matches are equal SHALL keep their usual order (Actions, Slash commands, Go to). With no search, the usual order applies. Sessions are not a group of the command palette: they have a scope of their own (command-palette).

#### Scenario: A command outranks an action
- **GIVEN** a session that advertises `compact`
- **WHEN** the user types `comp`
- **THEN** the Slash commands group is listed before the Actions group

#### Scenario: An action outranks the commands
- **GIVEN** a session that advertises `compact` and `worktree`
- **WHEN** the user types `sidebar`
- **THEN** the Actions group is listed first, and no slash command is listed

#### Scenario: No search
- **WHEN** the command palette opens
- **THEN** the groups are in their usual order

#### Scenario: No session open
- **WHEN** the command palette is opened on the Start page
- **THEN** no slash command group is shown

#### Scenario: A session never outranks a command
- **GIVEN** a session that advertises `compact`, and another session titled "compact the journal"
- **WHEN** the user types `compact` in the command palette
- **THEN** `compact` is the first row and no session is listed
