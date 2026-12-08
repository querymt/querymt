# session-deletion Specification

## Purpose

Defines what deleting a session, or dismissing a remote session, removes from the session database, so neither leaves stored history, cost records or per-session state behind, and so leftovers of earlier deletions are cleaned up once.

## Requirements

### Requirement: Deleting a session removes all of its stored data
Deleting a session SHALL remove its messages, journal events (including cost and accounting events), history epoch, remote sync state, profile binding, todo plan and revert states. Data of other sessions, workspaces and remote session bookmarks SHALL NOT be removed.

#### Scenario: Deleted session leaves no journal events
- **WHEN** a session with 200 stored events is deleted
- **THEN** reading that session's event stream returns no events
- **AND** the global event stream contains no event of that session

#### Scenario: Deleted session leaves no cost records
- **WHEN** a session with settled model request charges is deleted
- **THEN** the database holds no attempt or settlement event of that session

#### Scenario: Deleted session leaves no per-session state
- **WHEN** a session that has a profile binding, a history epoch and remote sync progress is deleted
- **THEN** none of those three records exists for that session id

#### Scenario: Other sessions are untouched by a delete
- **WHEN** one of two sessions is deleted
- **THEN** the other session's history, events and cost records read back unchanged

#### Scenario: Recreated session id starts with an empty journal
- **WHEN** a session is deleted and a session with the same id is created and emits an event
- **THEN** that session's event stream holds exactly that one event, numbered 1 within the session

### Requirement: Session deletion is atomic
Deleting a session SHALL either remove all of its stored data or none of it. A delete that fails SHALL report an error and SHALL leave the session, its messages and its events readable.

#### Scenario: Failed delete keeps the session
- **WHEN** removing a session's journal events fails while the session is being deleted
- **THEN** the delete reports a database error
- **AND** the session, its messages and its events are all still present

### Requirement: Deleting an unknown session is reported
Deleting a session id that has no session SHALL report that the session was not found and SHALL NOT remove any data.

#### Scenario: Unknown session id is not found
- **WHEN** a session id that does not exist is deleted
- **THEN** the result is a session-not-found error naming that id
- **AND** no event or message is removed

### Requirement: Dismissing a remote session removes its local copy
Removing a remote session's bookmark SHALL remove, in the same operation, this node's copy of that session's journal events, its history epoch, its remote sync state and its profile binding. When a local session with the same id exists, removing the bookmark SHALL remove only the bookmark. Sessions on the owner node SHALL NOT be changed.

#### Scenario: Dismissed remote session leaves no local copy
- **WHEN** a bookmarked remote session with 100 relayed events and stored sync progress is dismissed
- **THEN** reading that session's event stream on this node returns no events
- **AND** no sync progress, coverage or history epoch is stored for that session id

#### Scenario: Attaching again transfers the history again
- **WHEN** a dismissed remote session is bookmarked and attached again
- **THEN** its sync progress starts from zero and the owner's events are stored once each

#### Scenario: Removing a bookmark keeps a local session's history
- **WHEN** a bookmark is removed for an id that also has a local session with 50 events
- **THEN** the bookmark is gone and the local session's 50 events and its messages read back unchanged

#### Scenario: Failed dismissal keeps the bookmark
- **WHEN** removing the local copy's events fails while a remote session is being dismissed
- **THEN** the dismissal reports a database error
- **AND** the bookmark and every one of the session's relayed events are still present

### Requirement: Leftovers of earlier deletions are removed once
When a database is upgraded, journal events and per-session state of session ids that have no session SHALL be removed, provided every journal event of that id was produced on this node. Data of existing sessions, of bookmarked remote sessions, and of session ids that hold events relayed from another node SHALL be kept.

#### Scenario: Journal of a previously deleted session is removed
- **WHEN** a database holding 100 locally produced events and a profile binding for a session id that has no session is upgraded
- **THEN** none of those events and no profile binding for that id remain

#### Scenario: Bookmarked remote session is kept
- **WHEN** a database holding relayed events for a session id that has a remote session bookmark and no local session is upgraded
- **THEN** every one of those events is still present

#### Scenario: Relayed events without a bookmark are kept
- **WHEN** a database holding events relayed from another node for a session id that has neither a session nor a bookmark is upgraded
- **THEN** every one of those events is still present

#### Scenario: Existing session is kept by the cleanup
- **WHEN** a database holding a session with events is upgraded
- **THEN** that session's events are all still present, in the same order
