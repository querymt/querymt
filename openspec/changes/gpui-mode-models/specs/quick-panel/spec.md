# Spec Delta

## ADDED Requirements

### Requirement: The next quick chat's model follows its mode
Before the first prompt, the panel's model label SHALL show the model that a new session in the next quick chat's mode starts on (mode-models), and SHALL change at once when that mode changes. Picking a model in the panel before the first prompt SHALL make it that mode's most recently used model, for the panel and for sessions started elsewhere alike. The panel SHALL NOT keep a model choice of its own.

#### Scenario: Model label follows the quick chat's mode
- **GIVEN** the panel shows a new quick chat in Build mode, Build mode's most recent model is `inkling-2` and Plan mode's is `claude-opus-5`
- **WHEN** the user presses Tab to move the quick chat to Plan mode
- **THEN** the model label reads `claude-opus-5`, and the quick chat then started is in Plan mode on `claude-opus-5`

#### Scenario: Panel pick becomes the mode's model
- **GIVEN** the panel shows a new quick chat in Plan mode
- **WHEN** the user picks `gpt-5` in the panel's model picker
- **THEN** the panel's model label reads `gpt-5`, and the main window's Start page shows `gpt-5` in Plan mode

#### Scenario: Panel pick leaves other modes alone
- **GIVEN** the panel shows a new quick chat in Plan mode, and Build mode's most recent model is `inkling-2`
- **WHEN** the user picks `gpt-5` and then moves the quick chat to Build mode
- **THEN** the model label reads `inkling-2`

### Requirement: Shift+click swaps to the previous model
Shift+click on the panel's model label, in the bar before the first prompt and in a conversation's header, SHALL change the model to the first of the current mode's recent models (mode-models, model-picker "Recent group follows the mode") that is not the current model, without opening the model picker. It SHALL do nothing when there is no such model or while a model change is unconfirmed. A plain click SHALL open the model picker as before.

#### Scenario: Shift+click in a conversation
- **GIVEN** the panel shows a session in Build mode on `inkling-2`, and Build mode's recent models are `inkling-2` and `qwen3`
- **WHEN** the user Shift+clicks the model in the header
- **THEN** the session's model becomes `qwen3`, the model picker does not open, and a second Shift+click returns it to `inkling-2`

#### Scenario: Shift+click before the first prompt
- **GIVEN** the panel shows a new quick chat in Plan mode on `claude-opus-5`, and Plan mode's recent models are `claude-opus-5` and `gpt-5`
- **WHEN** the user Shift+clicks the model label
- **THEN** the label reads `gpt-5` and the model picker does not open

#### Scenario: Shift+click with no other recent model
- **GIVEN** the panel shows a session whose model is the only model ever used on its agent
- **WHEN** the user Shift+clicks the model in the header
- **THEN** nothing changes and the model picker does not open
