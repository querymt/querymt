## ADDED Requirements

### Requirement: Pending delegation stage on tool calls
A tool call SHALL hold the delegation stage carried in `_meta.querymt.delegation.stage` of its `tool_call_update`s, live and from a snapshot's `delegateToolCallUpdates`. The stage SHALL be cleared when the tool call is linked to a child session, reported `failed`, or given `_meta.querymt.delegation.stage` `null`. A stage that arrives after the tool call is linked to a child SHALL be ignored. Updates without that `_meta` SHALL leave the stage unchanged.

#### Scenario: Tool call holds a queued stage
- **WHEN** a `tool_call_update` for delegate tool call `t2` carries `_meta.querymt.delegation.stage` `queued`
- **THEN** the view's tool call `t2` holds delegation stage `queued`

#### Scenario: Linking a child clears the stage
- **WHEN** tool call `t2` holds stage `executing` and a `tool_call_update` then gives it `session` content referencing child `c2`
- **THEN** tool call `t2` is linked to `c2` and holds no delegation stage

#### Scenario: Failed delegate call clears the stage
- **WHEN** tool call `t2` holds stage `queued` and is then reported `failed`
- **THEN** tool call `t2` holds no delegation stage

#### Scenario: Delegation ended without a child clears the stage
- **WHEN** tool call `t2` holds stage `queued` and a `tool_call_update` then carries `_meta.querymt.delegation.stage` `null`
- **THEN** tool call `t2` holds no delegation stage and keeps its status

#### Scenario: Snapshot restores a queued stage
- **WHEN** a snapshot whose `delegateToolCallUpdates` holds stage `queued` for tool call `t2` is applied
- **THEN** the view's tool call `t2` holds delegation stage `queued`

#### Scenario: Pending stage agrees live and after a load
- **WHEN** a generated session with one queued delegation is applied once as its live stream, with the subagents capability, and once as a load snapshot
- **THEN** both views hold the same delegation stage on that delegate tool call

#### Scenario: Cancelled queued delegation agrees live and after a load
- **WHEN** a generated session whose queued delegation is then cancelled before it gets a slot is applied once as its live stream, with the subagents capability, and once as a load snapshot
- **THEN** neither view holds a delegation stage on that delegate tool call

### Requirement: Delegation links survive older history pages
Child-session links from a snapshot's summary and pending delegation stages from its `delegateToolCallUpdates` SHALL be kept for delegate tool calls the loaded window does not contain, and SHALL be applied when an older-history page brings those tool calls into the view.

#### Scenario: Older page links a delegate tool call
- **WHEN** a windowed snapshot's summary links tool call `t1` to child `c1`, `t1` is not in the window, and an older-history page containing `t1` is then applied
- **THEN** tool call `t1` in the view is linked to `c1`

#### Scenario: Older page restores a pending stage
- **WHEN** a windowed snapshot's `delegateToolCallUpdates` holds stage `queued` for tool call `t2`, `t2` is not in the window, and an older-history page containing `t2` is then applied
- **THEN** tool call `t2` in the view holds delegation stage `queued`

### Requirement: Live delegation updates for tool calls outside the view
A live `tool_call_update` that carries nothing but `_meta.querymt.delegation` and/or `session` content, for a tool call the view does not hold, SHALL NOT add a tool call to the view. Its stage or child link SHALL be kept, replacing what a snapshot kept for that tool call (a `null` stage drops the kept stage), and SHALL be applied when the tool call enters the view, from an older-history page or a later `tool_call`.

#### Scenario: Live stage for a tool call outside the window
- **WHEN** a windowed snapshot holds stage `queued` for tool call `t2` outside its window, a live `tool_call_update` then carries stage `executing` for `t2`, and an older-history page containing `t2` is then applied
- **THEN** the view gained no tool call from the live update
- **AND** after the page, the view holds exactly one tool call `t2`, with delegation stage `executing`

#### Scenario: Live child link for a tool call outside the window
- **WHEN** tool call `t1` is outside a windowed snapshot's window, a live `tool_call_update` then gives `t1` `session` content referencing child `c1`, and an older-history page containing `t1` is then applied
- **THEN** the view gained no tool call from the live update
- **AND** after the page, the view holds exactly one tool call `t1`, linked to `c1` and with no delegation stage
