# session-storage-write-volume Specification

## Purpose

Bounds what one journal append may modify, so that appending an event to a session that already has events writes only the new event and does not rewrite the row that maps the session to its journal key.

## Requirements

### Requirement: Appending to a known session writes only the new event
Appending a durable event to a session that already has journal events SHALL NOT modify any stored row that existed before the append, other than rows the event's own content requires (shared content it references, and the plan projection of a todo update). This SHALL hold for locally produced and relayed events.

#### Scenario: Second event of a session changes one row
- **WHEN** a durable event whose content requires no other rows (no shared content, tool definitions or todo plan update) is appended to a session that already has one event
- **THEN** exactly one row is inserted and no existing row is changed

#### Scenario: First event of a session registers it
- **WHEN** the first durable event of a session the journal does not know is appended, and its content requires no other rows
- **THEN** the journal registers the session and stores the event: two rows are inserted and no existing row is changed

#### Scenario: Relayed event of a known session changes one row
- **WHEN** a relayed durable event whose content requires no other rows is appended to a session that already has a relayed event
- **THEN** exactly one row is inserted and no existing row is changed
