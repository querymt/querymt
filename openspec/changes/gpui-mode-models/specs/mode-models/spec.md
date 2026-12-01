# Spec Delta

## Purpose

Defines which model each agent mode has and how the model of a new session and of an open session follows the mode, so a user who plans, builds and reviews with different models does not pick the model again at every mode change.

## ADDED Requirements

### Requirement: A mode's model is the one last picked in it
For each agent and each agent mode, the app SHALL remember one model: the model the user last picked while that mode was current, in a session, on the Start page, in setup or in the quick panel. Only an explicit pick SHALL set it. Starting a session, sending a prompt, opening a session, a model change the app makes when a mode changes, and a pick for a delegate SHALL NOT set it. A model served by a mesh node SHALL be kept apart from the same model on another machine.

#### Scenario: Pick in a session sets the mode's model
- **GIVEN** a session in Plan mode
- **WHEN** the user picks `claude-opus-5` in the model picker
- **THEN** `claude-opus-5` is Plan mode's model for that agent, and Build and Review mode's models are unchanged

#### Scenario: Prompt sets nothing
- **GIVEN** Build mode's model is `inkling-2`, and a session started by another client in Build mode on `qwen3`
- **WHEN** the user sends a prompt in it from this app
- **THEN** Build mode's model is still `inkling-2`

#### Scenario: Launch sets nothing
- **GIVEN** Review mode has no model, and the Start page in Review mode shows `gpt-5`
- **WHEN** the user starts a session
- **THEN** Review mode still has no model

#### Scenario: Same model on two machines
- **GIVEN** `qwen3` offered by the agent's own machine and by the mesh node `thor`
- **WHEN** the user picks `qwen3` on `thor` in Build mode
- **THEN** Build mode's model is `qwen3` on `thor`, not the agent's own `qwen3`

### Requirement: Mode models are kept in the preferences
The models SHALL be stored in the app's preferences file under the key `mode_picks`: an object from agent id to an object from mode id to one model selection key. A missing key SHALL read as no mode having a model. A mode's model the agent does not offer at the moment SHALL be kept and SHALL be treated as absent wherever a model is shown or chosen. Deleting an agent's configuration SHALL delete its entry.

#### Scenario: Mode model after a restart
- **GIVEN** Plan mode's model is `claude-opus-5`
- **WHEN** the app is restarted
- **THEN** Plan mode's model is still `claude-opus-5`

#### Scenario: Preferences without the key
- **GIVEN** a preferences file without `mode_picks`, with the model `gpt-5` chosen for new sessions
- **WHEN** the app starts
- **THEN** no mode has a model, and new sessions in every mode start on `gpt-5`

#### Scenario: Model no longer offered
- **GIVEN** Plan mode's model is `a`, the model chosen for new sessions is `b`, and the agent stops offering `a`
- **WHEN** the Start page is shown in Plan mode
- **THEN** it shows `b`, and it shows `a` again once the agent offers `a` again

#### Scenario: Deleted agent
- **WHEN** the user deletes an agent's configuration
- **THEN** the preferences hold no `mode_picks` entry for that agent

### Requirement: The model of a new session follows the mode
For a new session, the app SHALL use the launch mode's model, else the model last chosen for new sessions on that agent, else the first model the agent lists. Wherever the app shows the model of the next session (the Start page's model control and header, the quick panel's bar), it SHALL show that model and SHALL follow a change of the launch mode at once.

#### Scenario: Start page shows the mode's model
- **GIVEN** Build mode's model is `inkling-2` and Plan mode's is `claude-opus-5`, and the Start page is in Build mode
- **WHEN** the user presses Tab to move to Plan mode
- **THEN** the model control shows `claude-opus-5`, and after Shift+Tab it shows `inkling-2` again

#### Scenario: Mode without a model
- **GIVEN** Review mode has no model, and `gpt-5` was last chosen for new sessions
- **WHEN** the Start page is moved to Review mode
- **THEN** the model control shows `gpt-5`

#### Scenario: Session starts on the mode's model
- **GIVEN** the Start page in Plan mode showing `claude-opus-5`
- **WHEN** the user sends a prompt
- **THEN** the new session is in Plan mode and its model is `claude-opus-5`

### Requirement: A pick for new sessions
A pick for a new session (Start page, setup, quick panel before its first prompt) SHALL set the launch mode's model and the model chosen for new sessions, and SHALL leave the other modes' models unchanged.

#### Scenario: Pick in Plan leaves Build alone
- **GIVEN** Build mode's model is `inkling-2`, and the Start page is in Plan mode
- **WHEN** the user picks `claude-opus-5`
- **THEN** the Start page shows `claude-opus-5` in Plan mode and `inkling-2` in Build mode

### Requirement: A session's model follows its mode
When the agent confirms a mode change the user made in this app, the app SHALL put the session on a target model: the first the agent offers of the model this session last had in the new mode since it was opened, the new mode's model, and the model the session had, or had last been asked to change to, when the user changed the mode.

#### Scenario: Mode change switches the model
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's model is `claude-opus-5`
- **WHEN** the user presses Tab in the composer to move to Plan mode
- **THEN** the session's mode is Plan and its model is `claude-opus-5`

#### Scenario: Mode without a model keeps the session's model
- **GIVEN** a session in Build mode on `inkling-2`, and Review mode has no model
- **WHEN** the user changes the session to Review mode and the agent reports the session on `qwen3`
- **THEN** the app sends a model change to `inkling-2`, and the session ends in Review mode on `inkling-2`

#### Scenario: Round trip through the modes
- **GIVEN** a session in Build mode on `inkling-2`, with Plan mode's model `claude-opus-5` and Review mode's `gpt-5`
- **WHEN** the user presses Tab three times (Plan, Review, Build)
- **THEN** the session is in Build mode on `inkling-2`

#### Scenario: Another session's pick does not leak in
- **GIVEN** session S in Build mode on `inkling-2`, and after that the user picked `qwen3` in another session in Build mode
- **WHEN** the user changes S to Plan mode and back to Build mode
- **THEN** S is on `inkling-2`, not `qwen3`

### Requirement: The switch is sent only when needed
After a mode change the user made in this app, the app SHALL send a model change only when the model the agent reports differs from the target, and SHALL send none after a failed mode change.

#### Scenario: Agent already on the target
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode and the agent reports the session on `claude-opus-5`
- **THEN** no model change is sent

#### Scenario: Mode change fails
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode and the agent refuses
- **THEN** the session stays in Build mode on `inkling-2` and no model change is sent

### Requirement: The app does not switch the model on mode changes from elsewhere
A mode change this app did not ask for, whether reported by the agent, made by another client or carried by a session load, SHALL NOT make the app send a model change. The session SHALL show the model the agent reports.

#### Scenario: Agent reports a mode change
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's model is `claude-opus-5`
- **WHEN** the agent reports that the session is now in Plan mode
- **THEN** the session shows Plan mode and the model the agent reports, and no model change is sent

### Requirement: No pick while a mode change is unconfirmed
While a mode change this app asked for is unconfirmed, the session's model control SHALL show that it is busy and SHALL NOT accept a pick, just as the mode control does not accept a further mode change.

#### Scenario: Pick during a mode change
- **GIVEN** the user changed a session to Plan mode and the agent has not confirmed it
- **WHEN** the user tries to pick `gpt-5`
- **THEN** no model change is sent for that pick, and after the confirmation the session is on Plan mode's target

### Requirement: Overlapping model changes end on the last one
While a model change of a session is unconfirmed, a further model change, from a mode change or from a pick, SHALL wait for the confirmation and then be sent if the session is not already on it. Of several waiting, only the last SHALL be sent. The session SHALL end on the model asked for last.

#### Scenario: Pick during a model switch
- **GIVEN** a mode change has been confirmed and the app has asked for `claude-opus-5`, which the agent has not confirmed
- **WHEN** the user picks `gpt-5` in the model picker
- **THEN** after the confirmation `gpt-5` is sent, and the session ends on `gpt-5`

#### Scenario: Two mode changes in quick succession
- **GIVEN** a session in Build mode, with Plan mode's model `claude-opus-5` and Review mode's `gpt-5`, and an agent that confirms model changes slowly
- **WHEN** the user moves to Plan mode and, once the mode is confirmed, on to Review mode before the model change is confirmed
- **THEN** the session ends in Review mode on `gpt-5`

### Requirement: Mode changes while a turn runs
The app SHALL send the model change that follows a mode change while a turn runs exactly as it does while the session is idle. It SHALL NOT stop, restart or resend the running turn.

#### Scenario: Mode change during a running turn
- **GIVEN** a session with a running turn, in Build mode on `inkling-2`, and Plan mode's model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode
- **THEN** the mode change and then the model change to `claude-opus-5` are sent, and the turn keeps running
