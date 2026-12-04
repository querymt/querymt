# desktop-remote-sessions Specification

## Purpose

Defines how QueryMT Desktop shows whether a session hosted on another mesh node is connected to its owner, and how the user, or the app on its own, reconnects one that was opened while the owner was unreachable.

## Requirements

### Requirement: Detached remote session notice
When a session's load reports its remote attachment as detached, the session view SHALL show a notice above the composer. The notice SHALL name the owner node by its label, or by its id when there is no label, and SHALL offer a `Reconnect` command. The notice SHALL NOT replace or disable the composer.

#### Scenario: Session opened while its owner is offline
- **GIVEN** an agent that answers a session load with remote attachment state `detached` and node label `nas`
- **WHEN** the user opens the session
- **THEN** the view shows "nas is unreachable — showing the last saved copy." with a `Reconnect` button, and the composer accepts a prompt

#### Scenario: Attached remote session shows no notice
- **WHEN** the user opens a remote session whose load reports remote attachment state `attached`
- **THEN** no reconnect notice is shown

#### Scenario: Notice without a node label
- **GIVEN** a load that reports remote attachment state `detached` with node id `12D3KooWabc` and no node label
- **WHEN** the user opens the session
- **THEN** the notice names `12D3KooWabc`

### Requirement: Reconnect from the notice
`Reconnect` SHALL send `_querymt/remote/attachSession` for the session's node and session. While it runs, the button SHALL show a busy state and SHALL NOT start a second request. If the response reports `attached: true`, the app SHALL remove the notice, apply the returned configuration options, and load the session again. If it reports `attached: false` or fails, the notice SHALL stay and say that the node is still unreachable.

#### Scenario: Reconnect after the owner is back
- **GIVEN** a session shown with the detached notice, and an agent that answers `_querymt/remote/attachSession` with `attached: true` and options naming model `m2`
- **WHEN** the user presses `Reconnect`
- **THEN** the notice is removed, the model control shows `m2`, and the app sends `session/load` for the session

#### Scenario: Reconnect while the owner is still offline
- **GIVEN** a session shown with the detached notice, and an agent that answers `_querymt/remote/attachSession` with `attached: false`
- **WHEN** the user presses `Reconnect`
- **THEN** the notice stays and says "nas is still unreachable.", and no `session/load` is sent

#### Scenario: Reconnect pressed twice
- **WHEN** the user presses `Reconnect` twice before the first request answers
- **THEN** the app sends one `_querymt/remote/attachSession` request

### Requirement: Automatic reconnect on window activation
While a session view shows the detached notice, the app SHALL try the same reconnect without a busy state when its window becomes active. It SHALL do so at most once per 30 seconds per session, and not before the `retryAfterMs` the load reported has passed. An automatic attempt that does not attach SHALL leave the view unchanged.

#### Scenario: Window activated after the owner is back
- **GIVEN** a session shown with the detached notice, loaded more than 30 seconds ago, and an agent that answers `_querymt/remote/attachSession` with `attached: true`
- **WHEN** the window becomes active
- **THEN** the app sends `_querymt/remote/attachSession`, removes the notice and loads the session again

#### Scenario: Window activated again within 30 seconds
- **GIVEN** a session shown with the detached notice whose last automatic attempt was 10 seconds ago
- **WHEN** the window becomes active
- **THEN** no `_querymt/remote/attachSession` request is sent

#### Scenario: Window activated during the agent's cooldown
- **GIVEN** a session whose load reported `retryAfterMs` of 60000 forty seconds ago
- **WHEN** the window becomes active
- **THEN** no `_querymt/remote/attachSession` request is sent

#### Scenario: Automatic attempt while the owner is still offline
- **GIVEN** a session shown with the detached notice, and an agent that answers `_querymt/remote/attachSession` with `attached: false`
- **WHEN** an automatic attempt runs
- **THEN** the notice text is unchanged and no `session/load` is sent

### Requirement: A successful change clears the notice
When a prompt, model change, mode change or reasoning-effort change on a session shown with the detached notice succeeds, the app SHALL remove the notice.

#### Scenario: Model change reconnects the session
- **GIVEN** a session shown with the detached notice
- **WHEN** the user picks another model and the agent accepts the change
- **THEN** the notice is removed

#### Scenario: Failed change keeps the notice
- **GIVEN** a session shown with the detached notice
- **WHEN** the user changes the mode and the agent answers with a remote-connect error
- **THEN** the notice stays and the error is shown as for any failed option change

### Requirement: Configuration controls keep their values
A session load whose configuration options list is empty SHALL NOT clear the model, mode or reasoning-effort controls a session view already shows.

#### Scenario: Reload of a detached session keeps the controls
- **GIVEN** a session view showing mode `plan` and model `m1`
- **WHEN** the session is loaded again and the response has an empty `configOptions` list
- **THEN** the view still shows mode `plan` and model `m1`

### Requirement: Reconnect is keyboard reachable
`Reconnect` SHALL be reachable with the keyboard focus order of the session view, and SHALL be announced with an accessible name that includes the node.

#### Scenario: Reconnect by keyboard
- **GIVEN** a session shown with the detached notice
- **WHEN** the user moves focus to `Reconnect` with the keyboard and presses Enter
- **THEN** the reconnect starts as if the button was clicked
