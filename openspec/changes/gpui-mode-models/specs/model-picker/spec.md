# Spec Delta

## MODIFIED Requirements

### Requirement: Highlighted model row
The model picker SHALL highlight one selectable model row at a time, shown apart from the current-model mark. When the picker opens, the highlight SHALL be on the first recent row that is not the current model, else on the current model if it is listed, else on the first model, and that row SHALL be scrolled into view. When the search text changes, the highlight SHALL move to the first model of the new results. Group headings and "more" lines SHALL never be highlighted.

#### Scenario: Picker opens on the current model
- **GIVEN** the session uses `claude-sonnet-4-5` and no other model was used recently
- **WHEN** the user opens the model picker
- **THEN** the `claude-sonnet-4-5` row is highlighted and scrolled into view

#### Scenario: Picker opens on the previous model
- **GIVEN** a session in Build mode on `inkling-2`, whose mode's recent models are `inkling-2` and `claude-sonnet-4-5`
- **WHEN** the user opens the model picker and presses Enter
- **THEN** the `claude-sonnet-4-5` row was highlighted, and it becomes the session's model

#### Scenario: Highlight is in view when the picker opens
- **GIVEN** the delegate dialog edits a delegate routed to a model that is listed below the visible part of the list, with no recent models
- **WHEN** the list is shown
- **THEN** the list is scrolled so the highlighted row, the delegate's model, is visible

#### Scenario: Search moves the highlight to the best match
- **WHEN** the user types a search
- **THEN** the first model of the results is highlighted

### Requirement: What a pick changes
Picking a model, by click or Enter, SHALL change the route of the delegate being edited while the delegate dialog is editing one. Otherwise it SHALL change the open session's model on the session page, and, on the Start page and in setup, the model that new sessions in the launch mode start on (mode-models). A pick for a session or for new sessions SHALL count as a use of that model in the current mode.

#### Scenario: Enter in the delegate dialog
- **GIVEN** the delegate dialog is editing delegate `coder` in an open session
- **WHEN** the user highlights a model and presses Enter
- **THEN** `coder` is routed to that model and the session's own model does not change

#### Scenario: Enter on the Start page
- **GIVEN** the Start page is in Plan mode
- **WHEN** the user picks a model with Enter
- **THEN** it becomes the model for new sessions in Plan mode

#### Scenario: Delegate pick is not a mode's model
- **GIVEN** the delegate dialog is editing delegate `coder` in a session in Build mode
- **WHEN** the user picks `gpt-5` for the delegate
- **THEN** Build mode's recent models are unchanged

### Requirement: Searching models
The model search SHALL match against each model's name, id, provider and serving node together, following the app's search rules (picker-search). While searching, the picker SHALL list every match in one list, best first, without group headings, each row naming its provider and, for a mesh node's model, the node.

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
- **THEN** both `claude-sonnet-4-5` rows are the first two rows, each naming its provider, and no group heading is shown

## ADDED Requirements

### Requirement: Recent models rank first among similar matches
While searching, recently used models SHALL rank above other matches of similar quality, and the current mode's recent models above those of other modes. A recent model that matches only with gaps or typos SHALL NOT be listed before a model whose name contains the search contiguously.

#### Scenario: Recent model first among similar matches
- **GIVEN** the models `claude-sonnet-4` and `claude-sonnet-4-5`, of which only `claude-sonnet-4-5` is a recent model of the current mode
- **WHEN** the user searches `sonnet`
- **THEN** `claude-sonnet-4-5` is the first row

#### Scenario: Current mode's recent model before another mode's
- **GIVEN** `claude-sonnet-4` is a recent model of Plan mode only, `claude-sonnet-4-5` of Build mode only, and the picker is open for a session in Plan mode
- **WHEN** the user searches `sonnet`
- **THEN** `claude-sonnet-4` is listed before `claude-sonnet-4-5`

#### Scenario: A loose recent match does not overtake
- **GIVEN** the model `gpt-5`, not recent, and the recent model `gemini-pro-t5`
- **WHEN** the user searches `gpt5`
- **THEN** `gpt-5` is listed before `gemini-pro-t5`

### Requirement: Recent group follows the mode
With no search, the picker's first group SHALL list at most five models: the current model first, then the current mode's recently used models, newest first, then models recently used in other modes. Its heading SHALL read "Recent in ‹Mode›", or "Recent" where no mode applies (the delegate dialog). A row taken from another mode SHALL name that mode. A model listed in this group SHALL NOT be listed again under its provider. The group SHALL be left out when it would be empty.

#### Scenario: Recent group in Plan mode
- **GIVEN** a session in Plan mode on `inkling-2`, with Plan mode's recent models `claude-opus-5` and `gpt-5`, and Build mode's `inkling-2` and `qwen3`
- **WHEN** the user opens the model picker
- **THEN** the first group is headed "Recent in Plan" and lists `inkling-2` (marked current), `claude-opus-5`, `gpt-5` and `qwen3`, the last named "Build", and the highlight is on `claude-opus-5`

#### Scenario: Recent group on the Start page
- **GIVEN** the Start page in Review mode, where Review mode has no recorded model, `gpt-5` was last chosen for new sessions, and Build mode's recent model is `inkling-2`
- **WHEN** the user opens the model picker
- **THEN** the first group is headed "Recent in Review" and lists `gpt-5`, marked current, then `inkling-2`, named "Build"

#### Scenario: Recent group in the delegate dialog
- **GIVEN** the delegate dialog edits a delegate with its own recent models
- **WHEN** the list is shown
- **THEN** the first group is headed "Recent" and lists the delegate's route first, then that delegate's recent models, none of them naming a mode

#### Scenario: Recent model is not repeated under its provider
- **GIVEN** `claude-opus-5` is in the recent group
- **WHEN** the user scrolls to the Anthropic group
- **THEN** `claude-opus-5` is not listed there

#### Scenario: No recent group
- **GIVEN** an agent that has just connected, with no model chosen or used and a session whose model is unknown
- **WHEN** the user opens the model picker
- **THEN** the first group is a provider's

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
When the list of models changes while the picker is open (a refresh, a mesh node joining or leaving, model details arriving), the highlight SHALL stay on the model it was on. When that model is no longer listed, the highlight SHALL return to where it starts when the picker opens.

#### Scenario: Refresh while open
- **GIVEN** the highlight is on `gpt-5`, the seventh model
- **WHEN** a refresh adds three models above it
- **THEN** the highlight is on `gpt-5`, and Enter picks `gpt-5`

#### Scenario: Highlighted model disappears
- **GIVEN** the highlight is on a model served by the mesh node `thor`
- **WHEN** `thor` leaves the mesh and its models are no longer listed
- **THEN** the highlight is on the row it starts on when the picker opens
