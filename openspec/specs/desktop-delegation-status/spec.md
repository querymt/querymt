# desktop-delegation-status Specification

## Purpose

Shows in QueryMT Desktop what a delegate tool call's delegation is doing, whether it waits for a delegation slot, is starting, or has a child session to open, and makes its pill act accordingly.

## Requirements

### Requirement: Delegate pill shows a queued delegation
WHEN the view holds delegation stage `queued` for a delegate tool call that has no child session, the tool call's delegate pill SHALL read as queued (the target agent and the word `queued`), SHALL NOT look like a link, and SHALL offer a tooltip saying the delegation waits for one of this session's other delegations to finish and naming `[agent.delegation] max_parallel`.

#### Scenario: Queued delegation shows a queued pill
- **WHEN** a session's delegate tool call to `coder` has delegation stage `queued` and no child session
- **THEN** its pill shows `coder` and `queued`, has no link hover state, and its tooltip names `[agent.delegation] max_parallel`

### Requirement: Delegate pill shows a starting delegation
WHEN the view holds delegation stage `executing` for a delegate tool call that has no child session yet, the pill SHALL read as starting (the target agent and the word `starting`) and SHALL NOT look like a link.

#### Scenario: Executing delegation without a child shows starting
- **WHEN** a delegate tool call to `coder` has delegation stage `executing` and no child session
- **THEN** its pill shows `coder` and `starting` and has no link hover state

### Requirement: Delegate pill of a delegation that ended without a child
WHEN a delegate tool call's delegation ends before it creates a child session, its pill SHALL stop reading as queued or starting without the user reopening the session: it SHALL show only the target agent, SHALL NOT look like a link and SHALL have no tooltip.

#### Scenario: Queued pill of a cancelled delegation
- **WHEN** a delegate tool call to `coder` shows a queued pill while the session is open, and the agent then reports its delegation stage `null`
- **THEN** its pill shows `coder` only, without `queued` and without a tooltip, and has no link hover state

### Requirement: Delegate pill opens the child once linked
WHEN a delegate tool call is linked to a child session, its pill SHALL read as a link to that child, and clicking it SHALL open the child session with Back returning to the parent. A queued or starting pill SHALL turn into this link without the user reopening the session.

#### Scenario: Queued pill becomes a link when the child is created
- **WHEN** a delegate tool call shows a queued pill and the agent then announces its child session `c1` while the session is open
- **THEN** the pill shows the link state, and clicking it opens `c1`

#### Scenario: Pill of a session opened after the child was created
- **WHEN** a session whose delegation waited and later created child `c1` while the session was not open is opened
- **THEN** its delegate pill shows the link state, and clicking it opens `c1`

### Requirement: Clicking a pill without a child does nothing
Clicking a delegate pill that has no child session SHALL neither open a session nor expand or collapse the tool call's card. Clicking elsewhere on the card's header row SHALL keep toggling the card.

#### Scenario: Clicking a queued pill does not toggle the card
- **WHEN** the user clicks the queued pill of a collapsed delegate tool call
- **THEN** the card stays collapsed and the shown session does not change

#### Scenario: Clicking the header row still toggles the card
- **WHEN** the user clicks the header row of a collapsed delegate tool call outside its pill
- **THEN** the card expands
