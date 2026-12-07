# Spec Delta

## Purpose

Defines how a `qmt://mesh/join/…` invite link opened outside QueryMT Desktop reaches the app and leads to its Join dialog, so that a person who is sent an invite can act on it by opening it.

## ADDED Requirements

### Requirement: The installed app registers the qmt scheme
Native installs of QueryMT Desktop on macOS, Windows and Linux SHALL register the app as the handler of `qmt://` links. Registration SHALL NOT take over any other scheme and SHALL NOT require the app to be running.

#### Scenario: Link opened with the app closed
- **GIVEN** an installed app that is not running
- **WHEN** the user opens `qmt://mesh/join/TOKEN` from a browser or a chat
- **THEN** the operating system starts the app, and the app opens the Join dialog with that link

### Requirement: A running app receives the link
When the app is already running, a second launch with a `qmt://` link SHALL hand the link to the running instance and exit, and SHALL NOT open a second window or a second agent. The running instance SHALL bring its window forward and open the Join dialog with the link.

#### Scenario: Link opened with the app running
- **GIVEN** a running app showing the Sessions page
- **WHEN** the user opens `qmt://mesh/join/TOKEN`
- **THEN** the same window comes forward, the Join dialog opens over the Sessions page with the link filled in, and no second instance remains

### Requirement: A link never joins by itself
Receiving a link SHALL only open the Join dialog filled in. The app SHALL send no `querymt/mesh/join` and SHALL NOT restart an agent until the user presses `Join`. If the Join dialog already holds a different link, the app SHALL replace it only after the user is shown both and chooses the new one.

#### Scenario: Link received while a join is in progress
- **GIVEN** a join that is connecting
- **WHEN** a second link arrives
- **THEN** the running join is not interrupted and the new link is offered after it finishes

#### Scenario: Link received while the dialog holds another link
- **GIVEN** a Join dialog with link A that has not been joined
- **WHEN** link B arrives
- **THEN** the dialog shows both and joins nothing until the user chooses one

### Requirement: Unusable links are reported, not ignored
A `qmt://` link that is not `mesh/join` with a decodable invite SHALL open the Join dialog with the link shown and the reason ("This is not a QueryMT invite link"), and SHALL NOT be passed to an agent. Link text SHALL NOT be written to logs beyond its scheme and path prefix.

#### Scenario: Unknown qmt link
- **WHEN** the app receives `qmt://something/else`
- **THEN** the Join dialog opens with that text, says it is not a QueryMT invite link, and `Join` is disabled

### Requirement: No handling in the browser build
The web build SHALL NOT claim to handle `qmt://` links. The Join dialog SHALL stay available there for pasted links when the connected agent has mesh.

#### Scenario: Paste in the web build
- **GIVEN** the web build connected to a mesh-on agent
- **WHEN** the user opens `Join with invite` and pastes a link
- **THEN** the dialog previews and joins it as in the native app
