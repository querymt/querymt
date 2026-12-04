# Spec Delta

## MODIFIED Requirements

### Requirement: Sessions that keep the agent-level commands
A session without a working directory, an agent with command discovery off or unconfigured, and a session hosted on another mesh node SHALL keep the agent-level commands, or none. A session counts as hosted on another mesh node when it is bookmarked as remote, whether or not an attachment to its owner is installed.

#### Scenario: Session without a working directory keeps the agent-level commands
- **GIVEN** an agent with startup commands
- **WHEN** a session has no working directory
- **THEN** its catalog and expansion use the agent-level commands

#### Scenario: Discovery switched off
- **GIVEN** an agent with command discovery disabled
- **WHEN** a session opens in a folder that holds `.qmt/commands/explain.md`
- **THEN** `explain` is not advertised and `/explain` is not expanded

#### Scenario: Remote session opened while its owner was unreachable
- **GIVEN** an agent whose own folder holds `.qmt/commands/explain.md`, and a bookmarked remote session loaded from the local copy with no attachment installed
- **WHEN** the agent advertises the session's command catalog
- **THEN** `explain` is not advertised, and the catalog holds the same built-in commands as for the same session while attached
