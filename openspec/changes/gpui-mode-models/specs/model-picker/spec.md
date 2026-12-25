# Spec Delta

## MODIFIED Requirements

### Requirement: Highlighted model row
The model picker SHALL highlight one selectable model row at a time, shown apart from the current-model mark. When the picker opens, the highlight SHALL be on the first "Recent" row that is not the current model, else on the current model if it is listed, else on the first model, and that row SHALL be scrolled into view. When the search text changes, the highlight SHALL move to the first model of the new results. Group headings and "more" lines SHALL never be highlighted.

#### Scenario: Picker opens on the current model
- **GIVEN** the session uses `claude-sonnet-4-5` and no other model was picked recently
- **WHEN** the user opens the model picker
- **THEN** the `claude-sonnet-4-5` row is highlighted and scrolled into view

#### Scenario: Picker opens on the previous model
- **GIVEN** a session on `inkling-2`, and the agent's recent picks are `inkling-2` and `claude-sonnet-4-5`
- **WHEN** the user opens the model picker and presses Enter
- **THEN** the `claude-sonnet-4-5` row was highlighted, and it becomes the session's model

#### Scenario: Highlight is in view when the picker opens
- **GIVEN** the model picker was scrolled down the list and closed
- **WHEN** the user opens it again
- **THEN** the list is scrolled so the highlighted row is visible

#### Scenario: Search moves the highlight to the best match
- **WHEN** the user types a search
- **THEN** the first model of the results is highlighted

### Requirement: What a pick changes
Picking a model, by click or Enter, SHALL change the route of the delegate being edited while the delegate dialog is editing one. Otherwise it SHALL change the open session's model on the session page, and the model for new sessions on the Start page and in setup. A pick for a session or for new sessions SHALL become the current mode's model (mode-models) and the first of the agent's recent picks.

#### Scenario: Enter in the delegate dialog
- **GIVEN** the delegate dialog is editing delegate `coder` in an open session
- **WHEN** the user highlights a model and presses Enter
- **THEN** `coder` is routed to that model and the session's own model does not change

#### Scenario: Enter on the Start page
- **GIVEN** the Start page is in Plan mode
- **WHEN** the user picks a model with Enter
- **THEN** it becomes the model for new sessions in Plan mode and the first of the agent's recent picks

#### Scenario: Delegate pick is not a mode's model
- **GIVEN** the delegate dialog is editing delegate `coder` in a session in Build mode
- **WHEN** the user picks `gpt-5` for the delegate
- **THEN** Build mode's model and the agent's recent picks are unchanged

### Requirement: Searching models
The model search SHALL match against each model's name, id, provider and serving node together, following the app's search rules (picker-search). While searching, the picker SHALL list every match, whatever its source: those ready to use and those to download, each ordered by match quality alone, the part with the best match first, each row naming its provider and, for a mesh node's model, the node. Whether a model was picked recently SHALL NOT change its place in the results.

#### Scenario: Words across fields
- **WHEN** the user searches `anthropic sonnet`
- **THEN** Anthropic's Sonnet models are listed

#### Scenario: Version written differently
- **WHEN** the user searches `sonnet 4.5` and a model's id is `claude-sonnet-4-5`
- **THEN** that model is listed

#### Scenario: Best match first
- **WHEN** the user searches `gpt5`
- **THEN** models whose name or id is `gpt-5…` are listed before models that only match loosely

#### Scenario: One list across providers
- **GIVEN** the provider `openrouter` offers `claude-sonnet-4-5` and ten other models with `son` in their names, and the provider `anthropic` offers `claude-sonnet-4-5`
- **WHEN** the user searches `sonnet 4 5`
- **THEN** both `claude-sonnet-4-5` rows are the first two rows, each naming its provider

#### Scenario: A recent pick does not move up
- **GIVEN** the models `gpt-5`, not picked recently, and `gemini-pro-t5`, the agent's most recent pick
- **WHEN** the user searches `gpt5`
- **THEN** `gpt-5` is listed before `gemini-pro-t5`

## ADDED Requirements

### Requirement: Recent group
With no search, the picker's first group SHALL be headed "Recent" and SHALL list at most ten models: the current model first, then the agent's recent picks, newest first. The agent's recent picks SHALL be the last ten models picked for a session or for new sessions on that agent, from any surface, kept in the preferences as `recent_models`. A model listed in this group SHALL NOT be listed again under its provider. The group SHALL be left out when it would be empty.

#### Scenario: Recent group in a session
- **GIVEN** a session on `inkling-2`, and the agent's recent picks are `claude-opus-5`, `inkling-2` and `gpt-5`
- **WHEN** the user opens the model picker
- **THEN** the first group is headed "Recent" and lists `inkling-2` (marked current), `claude-opus-5` and `gpt-5`, and the highlight is on `claude-opus-5`

#### Scenario: Quick panel pick is a recent pick
- **GIVEN** the user picked `gpt-5` in the quick panel
- **WHEN** the user opens the model picker in the main window for the same agent
- **THEN** `gpt-5` is in the "Recent" group

#### Scenario: Recent model is not repeated under its provider
- **GIVEN** `claude-opus-5` is in the "Recent" group
- **WHEN** the user scrolls to the Anthropic group
- **THEN** `claude-opus-5` is not listed there

#### Scenario: No recent group
- **GIVEN** an agent that has just connected, with no model picked and a session whose model is unknown
- **WHEN** the user opens the model picker
- **THEN** the first group is a provider's

### Requirement: Recent group in the delegate dialog
In the delegate dialog the "Recent" group SHALL list the delegate's route first, then that delegate's own recent models, and SHALL NOT list the agent's recent picks.

#### Scenario: Recent group in the delegate dialog
- **GIVEN** the delegate dialog edits a delegate with its own recent models
- **WHEN** the list is shown
- **THEN** the first group is headed "Recent" and lists the delegate's route first, then that delegate's recent models

### Requirement: The mouse moves the highlight
Moving the mouse over a model row SHALL move the highlight to that row, so that no second row looks highlighted and Enter picks the row the mouse is on. The list scrolling under a resting mouse SHALL NOT move the highlight.

#### Scenario: Hover then Enter
- **GIVEN** the highlight is on the first model
- **WHEN** the user moves the mouse over the fourth model and presses Enter
- **THEN** only the fourth model's row was highlighted, and the fourth model is picked

#### Scenario: Arrow keys with a resting mouse
- **GIVEN** the mouse rests over the second model
- **WHEN** the user presses Down three times, scrolling the list under the mouse
- **THEN** the highlight is three models further down, not on the row under the mouse

### Requirement: The highlight stays on its model when the list changes
When the list of models changes while the picker is open (a refresh, a mesh node joining or leaving, model details arriving), the highlight SHALL stay on the model it was on. When that model is no longer listed, the highlight SHALL return to where it starts when the picker opens, and that row SHALL be scrolled into view.

#### Scenario: Refresh while open
- **GIVEN** the highlight is on `gpt-5`, the seventh model
- **WHEN** a refresh adds three models above it
- **THEN** the highlight is on `gpt-5`, and Enter picks `gpt-5`

#### Scenario: Highlighted model disappears
- **GIVEN** the highlight is on a model served by the mesh node `thor`
- **WHEN** `thor` leaves the mesh and its models are no longer listed
- **THEN** the highlight is on the row it starts on when the picker opens, and that row is scrolled into view
