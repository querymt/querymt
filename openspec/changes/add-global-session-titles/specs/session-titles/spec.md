# Session Titles

## ADDED Requirements

### Requirement: One title model serves all profiles
`[services.session_title]` SHALL accept `provider` and `model` (required, not blank) and `reasoning_effort` (`low`, `medium`, `high` or `max`). Its presence SHALL turn the service on for the sessions of every profile unless `enable = false`. Titles SHALL be requested only from that provider and model. Any other key, including `enabled`, SHALL be an error of this service alone.

#### Scenario: Two profiles use the same title model
- **GIVEN** the section names a title model and two profiles use other chat models
- **WHEN** a new session of each profile finishes its first turn
- **THEN** both titles come from that title model, each made from its own session

#### Scenario: Chat works without a usable title service
- **WHEN** the section is missing, disabled, invalid or names an unavailable provider
- **THEN** turns complete as before and no other model is asked for a title

### Requirement: A new session gets one automatic attempt
The first interactive turn that completes successfully in a new unnamed root session created on this node SHALL start one title request in the background. The request SHALL NOT delay the reply or later prompts. The attempt SHALL NOT be repeated after a failure, a later turn or a restart. Delegated, forked, scheduled and previously stored sessions SHALL NOT get one.

#### Scenario: Chat continues while a title is pending
- **WHEN** the title model is slow and the user sends another prompt
- **THEN** both turns complete, one title request is made and its result appears when it arrives

#### Scenario: A failed attempt is final
- **WHEN** the title request fails and the session is used again, also after a restart
- **THEN** the initial prompt stays the title and no second automatic request is made

#### Scenario: Turns that do not count
- **WHEN** a turn fails, is cancelled, is stopped by a limit or was started by a schedule
- **THEN** no title is requested for it

### Requirement: Only bounded visible text is sent
A request SHALL hold at most 4,096 Unicode characters of user prompts and final answers, and no tools. Attachments, tool data, reasoning, system prompts, hook context, injected messages and undone turns MUST NOT be sent. It SHALL end after 15 seconds.

#### Scenario: Hidden content stays out
- **GIVEN** a session with reasoning, images, tool calls, hook context and an undone turn
- **WHEN** its title is regenerated
- **THEN** the request holds only recent visible prompt and answer text

### Requirement: Manual titles always win
The shown title SHALL be the manual name, else the generated title, else the initial prompt, in lists, search, load and live updates. A generated title SHALL be stored only if neither title changed since its request began. Resetting the name SHALL reveal the generated title without a model request.

#### Scenario: An edit during generation is kept
- **WHEN** the user renames the session or resets its name while a title is generated
- **THEN** the edit stays, and a regeneration in progress reports the conflict

#### Scenario: Regenerating below a manual title
- **WHEN** the user regenerates the title of a renamed session and later resets the name
- **THEN** the name stays until the reset, the result says that it was kept, and the reset shows the generated title

### Requirement: Clients regenerate through the service
The service SHALL offer the public operation `regenerate` with input `sessionId`. It SHALL return `title`, `updatedAt`, `generatedTitle` and `manualTitleKept`. An invalid input, an unknown or remote session or one without text SHALL be rejected. A failed request SHALL keep the title and give a reason without provider details.

#### Scenario: Unusable answer
- **WHEN** the answer is empty, cut off, longer than 80 characters or has several lines
- **THEN** the operation fails and the title stays

#### Scenario: Remote session
- **WHEN** the session is a bookmark of a session on another node
- **THEN** the operation is rejected and no request is made

### Requirement: Title spend belongs to the session
Every title request SHALL be recorded for its session with purpose `session_title`, including requests whose answer is unusable. It SHALL NOT count as a chat step or as context use.

#### Scenario: Unusable answers are recorded
- **WHEN** the model reports usage for an answer that is no valid title
- **THEN** the session's `session_title` spend includes it and its chat spend is unchanged

### Requirement: Desktop offers regeneration in the title row
The **Edit title** row of the sidebar, Sessions list and session header menus SHALL have a trailing **Regenerate title** button. It SHALL close the menu and act without a dialog. It SHALL be disabled while a title change is pending or the agent has no ready title service. The old title SHALL stay visible with a pending mark until the result is shown. A failure or a kept manual title SHALL be reported in a notification.

#### Scenario: Regenerating from any menu
- **WHEN** the user presses the button in one of the three menus
- **THEN** no editor opens, the title is marked as pending and all title surfaces show the result

#### Scenario: Agents without the service
- **WHEN** the agent does not know services or its title service is not ready
- **THEN** the button is disabled and editing titles works as before
