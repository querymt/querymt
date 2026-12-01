# Spec Delta

## Purpose

Defines how the app remembers which models are used in which agent mode, and how the model of a new session and of an open session follows the mode, so a user who plans, builds and reviews with different models does not pick the model again at every mode change.

## ADDED Requirements

### Requirement: Model use is recorded per agent and mode
The app SHALL keep, for each agent and each agent mode, the models most recently used in that mode, newest first, five at most. A model SHALL count as used in a mode when the user picks it while that mode is current, starts a session in that mode, or sends a prompt from this app in a session in that mode. A model served by a mesh node SHALL be kept apart from the same model on another machine. Opening or showing a session SHALL record nothing.

#### Scenario: Pick records the mode
- **GIVEN** a session in Plan mode
- **WHEN** the user picks `claude-opus-5` in the model picker
- **THEN** `claude-opus-5` is the most recent model of Plan mode for that agent, and the lists of Build and Review are unchanged

#### Scenario: Launch records the mode
- **GIVEN** the Start page in Review mode with the model `gpt-5`
- **WHEN** the user starts a session
- **THEN** `gpt-5` is the most recent model of Review mode for that agent

#### Scenario: Prompt records the mode
- **GIVEN** a session started by another client, in Build mode on `inkling-2`, which this app has never used
- **WHEN** the user sends a prompt in it from this app
- **THEN** `inkling-2` is the most recent model of Build mode for that agent

#### Scenario: Opening a session records nothing
- **GIVEN** a session in Plan mode on `claude-opus-5`, and `gpt-5` as the most recent model of Plan mode
- **WHEN** the user opens that session and sends nothing
- **THEN** `gpt-5` is still the most recent model of Plan mode

#### Scenario: Sixth model drops the oldest
- **GIVEN** five models recorded for Build mode
- **WHEN** a sixth model is used in Build mode
- **THEN** the list holds the sixth first and the four used before it, and the oldest is gone

#### Scenario: Used model moves to the front
- **GIVEN** Build mode's list is `a`, `b`, `c`
- **WHEN** the user sends a prompt in a Build session on `c`
- **THEN** the list is `c`, `a`, `b`

#### Scenario: Same model on two machines
- **GIVEN** `qwen3` offered by the agent's own machine and by the mesh node `thor`
- **WHEN** the user picks `qwen3` on `thor` in Build mode
- **THEN** Build mode's most recent model is `qwen3` on `thor`, not the agent's own `qwen3`

### Requirement: Recorded models are kept in the preferences
The lists SHALL be stored in the app's preferences file under the key `mode_models`: an object from agent id to an object from mode id to a list of model selection keys, newest first, five at most per mode. A missing key SHALL read as no history. A recorded model the agent does not offer at the moment SHALL be kept and SHALL be skipped wherever a model is shown or chosen. Deleting an agent's configuration SHALL delete its lists.

#### Scenario: History after a restart
- **GIVEN** `claude-opus-5` is the most recent model of Plan mode
- **WHEN** the app is restarted
- **THEN** `claude-opus-5` is still the most recent model of Plan mode

#### Scenario: Preferences from an older build
- **GIVEN** a preferences file without `mode_models`, with the model `gpt-5` chosen for new sessions
- **WHEN** the app starts
- **THEN** no mode has a recorded model, and new sessions in every mode start on `gpt-5`

#### Scenario: Model no longer offered is skipped
- **GIVEN** Plan mode's list is `a`, `b`, and the agent stops offering `a`
- **WHEN** the Start page is shown in Plan mode
- **THEN** it shows `b`, and it shows `a` again once the agent offers `a` again

#### Scenario: Deleted agent
- **WHEN** the user deletes an agent's configuration
- **THEN** the preferences hold no `mode_models` entry for that agent

### Requirement: The model of a new session follows the mode
For a new session, the app SHALL use the launch mode's most recently used model that the agent offers. For a mode without one, it SHALL use the model last chosen for new sessions on that agent, else the first model the agent lists. Wherever the app shows the model of the next session (the Start page's model control and header, the quick panel's bar), it SHALL show that model and SHALL follow a change of the launch mode at once.

#### Scenario: Start page shows the mode's model
- **GIVEN** Build mode's most recent model is `inkling-2` and Plan mode's is `claude-opus-5`, and the Start page is in Build mode
- **WHEN** the user presses Tab to move to Plan mode
- **THEN** the model control shows `claude-opus-5`, and after Shift+Tab it shows `inkling-2` again

#### Scenario: Mode without history
- **GIVEN** Review mode has no recorded model, and `gpt-5` was last chosen for new sessions
- **WHEN** the Start page is moved to Review mode
- **THEN** the model control shows `gpt-5`

#### Scenario: Session starts on the mode's model
- **GIVEN** the Start page in Plan mode showing `claude-opus-5`
- **WHEN** the user sends a prompt
- **THEN** the new session is in Plan mode and its model is `claude-opus-5`

### Requirement: Choosing a model for new sessions
Picking a model for a new session, on the Start page, in setup or in the quick panel before its first prompt, SHALL make it the launch mode's most recently used model. A mode that has a recorded model of its own SHALL keep it.

#### Scenario: Pick in Plan leaves Build alone
- **GIVEN** Build mode's most recent model is `inkling-2`, and the Start page is in Plan mode
- **WHEN** the user picks `claude-opus-5`
- **THEN** the Start page shows `claude-opus-5` in Plan mode and `inkling-2` in Build mode

### Requirement: A session's model follows its mode
After the agent confirms a mode change the user made in this app, the app SHALL change the session's model to the model that session last had in the new mode since it was opened, else to the new mode's most recently used model the agent offers, else it SHALL send no model change. It SHALL NOT send its target when the agent reports the session on it, nor after a failed mode change.

#### Scenario: Mode change switches the model
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the user presses Tab in the composer to move to Plan mode
- **THEN** the session's mode is Plan and its model becomes `claude-opus-5`

#### Scenario: Mode without a model sends no model change
- **GIVEN** a session in Build mode on `inkling-2`, and Review mode has no recorded model
- **WHEN** the user changes the session to Review mode
- **THEN** the app sends no model change, and the session shows the model the agent reports after the mode change (`inkling-2`, or the agent's own model for Review mode)

#### Scenario: Same model sends nothing
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's most recent model is `inkling-2`
- **WHEN** the user changes the session to Plan mode and the agent reports the session on `inkling-2`
- **THEN** no model change is sent

#### Scenario: Mode change fails
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode and the agent refuses
- **THEN** the session stays in Build mode on `inkling-2` and no model change is sent

### Requirement: The agent's own model for a mode
The agent may move the session to its own model for a mode, and the app SHALL show the model the agent reports. When the setting is on and the app has a target for a mode change the user made in this app, the app SHALL send its target even when the agent reported its own model for the mode. When the app has no target, when the setting is off, or when the mode change came from elsewhere, the app SHALL NOT change the model the agent reports.

#### Scenario: The app's target replaces the agent's model
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode and the agent reports the session on `qwen3`
- **THEN** the app sends a model change to `claude-opus-5`, and the session ends on `claude-opus-5`

#### Scenario: Without a target the agent's model stays
- **GIVEN** a session in Build mode on `inkling-2`, and Review mode has no recorded model
- **WHEN** the user changes the session to Review mode and the agent reports the session on `qwen3`
- **THEN** no model change is sent and the session shows `qwen3`

### Requirement: Going round the modes returns to the same model
Changing a session's mode away and back, with no model picked in between, SHALL leave the session on the model it had before, whatever models other sessions used in the meantime.

#### Scenario: Round trip through the modes
- **GIVEN** a session in Build mode on `inkling-2`, with Plan mode's most recent model `claude-opus-5` and Review mode's `gpt-5`
- **WHEN** the user presses Tab three times (Plan, Review, Build)
- **THEN** the session is in Build mode on `inkling-2`

#### Scenario: Another session's use does not leak in
- **GIVEN** session S in Build mode on `inkling-2`, and after that another session used `qwen3` in Build mode
- **WHEN** the user changes S to Plan mode and back to Build mode
- **THEN** S is on `inkling-2`, not `qwen3`

### Requirement: The app does not switch the model on mode changes from elsewhere
A mode change this app did not ask for, whether reported by the agent, made by another client or carried by a session load, SHALL NOT make the app send a model change. The session SHALL show the model the agent reports, which may be the agent's own model for the new mode.

#### Scenario: Agent reports a mode change
- **GIVEN** a session in Build mode on `inkling-2`, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the agent reports that the session is now in Plan mode
- **THEN** the session shows Plan mode and the model the agent reports, and no model change is sent

### Requirement: Overlapping model changes end on the last one
While a model change of a session is unconfirmed, a further model change, from a mode change or from a pick, SHALL wait for the confirmation and then be sent. Of several waiting, only the last SHALL be sent. The session SHALL end on the model asked for last.

#### Scenario: Pick during a switch
- **GIVEN** a mode change has asked for `claude-opus-5` and the agent has not confirmed it
- **WHEN** the user picks `gpt-5` in the model picker
- **THEN** after the confirmation `gpt-5` is sent, and the session ends on `gpt-5`

#### Scenario: Two mode changes in quick succession
- **GIVEN** a session in Build mode, with Plan mode's most recent model `claude-opus-5` and Review mode's `gpt-5`, and an agent that confirms model changes slowly
- **WHEN** the user moves to Plan mode and, once the mode is confirmed, on to Review mode before the model change is confirmed
- **THEN** the session ends in Review mode on `gpt-5`

### Requirement: Mode changes while a turn runs
The app SHALL send the model change that follows a mode change while a turn runs exactly as it does while the session is idle. It SHALL NOT stop, restart or resend the running turn.

#### Scenario: Mode change during a running turn
- **GIVEN** a session with a running turn, in Build mode on `inkling-2`, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode
- **THEN** the mode change and then the model change to `claude-opus-5` are sent, and the turn keeps running

### Requirement: Setting to switch the model with the mode
The preferences SHALL hold `mode_switches_model`, a boolean that reads as true when missing, shown in Settings as a switch labelled "Switch model with the mode". While it is false, changing a session's mode SHALL NOT make the app send a model change (the agent may still move it). The setting SHALL NOT affect the model of new sessions, the recording of use, or the model picker. A value of another type is handled as the preferences file handles any malformed value; this change adds no rule for it.

#### Scenario: Switch turned off
- **GIVEN** "Switch model with the mode" is off, a session in Build mode on `inkling-2`, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the user changes the session to Plan mode
- **THEN** the app sends no model change, and the session shows the model the agent reports after the mode change (`inkling-2`, or the agent's own model for Plan mode)

#### Scenario: Setting is on by default
- **GIVEN** a preferences file without `mode_switches_model`
- **WHEN** the user opens Settings
- **THEN** "Switch model with the mode" is shown on

#### Scenario: Off does not affect new sessions
- **GIVEN** "Switch model with the mode" is off, and Plan mode's most recent model is `claude-opus-5`
- **WHEN** the Start page is moved to Plan mode
- **THEN** the model control shows `claude-opus-5`
