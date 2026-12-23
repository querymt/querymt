# Spec Delta

## Purpose

Bounds how much the session store writes to disk for a given amount of session activity, so that long agent runs do not wear storage by committing every event on its own and rewriting the same pages each time.

## ADDED Requirements

### Requirement: Durable events produced close together share a commit
Durable events of one session whose producer does not wait for them SHALL be persisted in one transaction when they are produced within 50 ms of the oldest event of that session that is not yet persisted. Other storage writes of the session between those events SHALL NOT split the group. One transaction SHALL hold at most 64 events.

#### Scenario: Events separated by message writes share one commit
- **WHEN** a session produces five durable events that no producer waits for within 50 ms, and stores a message between each pair
- **THEN** the five events are persisted in one transaction
- **AND** the write-ahead log holds five commits in total: four for the messages and one for the events

#### Scenario: Events further apart than the window commit separately
- **WHEN** a session produces two durable events that no producer waits for, 200 ms apart
- **THEN** each event is persisted in its own transaction

#### Scenario: A full group is committed without waiting
- **WHEN** a session produces 65 durable events that no producer waits for at once
- **THEN** the first 64 are persisted in one transaction before 50 ms have passed
- **AND** the 65th is persisted in a later transaction

### Requirement: An awaited event is committed without delay
A durable event whose producer waits for it to be persisted SHALL be committed without waiting for the grouping window. Events of the same session that were waiting when it was produced SHALL be committed in the same transaction, before it in production order.

#### Scenario: Awaited event ends the window
- **WHEN** a session produces a durable event that no producer waits for and, 5 ms later, an event whose producer waits for it
- **THEN** both events are persisted in one transaction
- **AND** the waiting producer continues without waiting for the rest of the 50 ms

#### Scenario: Awaited event alone is not delayed
- **WHEN** a session produces one durable event whose producer waits for it and no other event is waiting
- **THEN** the event is persisted and its producer continues before 50 ms have passed

### Requirement: Waiting events are persisted when their session stops
Durable events that are waiting for the grouping window SHALL be persisted when the session is retired or its event stream is flushed, before that operation completes. A session that was deleted SHALL NOT have waiting events written after the deletion.

#### Scenario: Retiring a session persists its waiting event
- **WHEN** a session produces a durable event that no producer waits for and is retired 5 ms later
- **THEN** the event is in the journal when the retirement completes

#### Scenario: Deleting a session discards its waiting event
- **WHEN** a session produces a durable event that no producer waits for and is deleted 5 ms later
- **THEN** the journal holds no event of that session after the deletion completes and none appears afterwards

### Requirement: Appending to a known session writes only the new event
Appending a durable event to a session that already has journal events SHALL NOT modify any stored row that existed before the append, other than rows the event's own content requires (shared content it references, and the plan projection of a todo update). This SHALL hold for locally produced and relayed events.

#### Scenario: Second event of a session changes one row
- **WHEN** a durable event with a payload below the content-sharing threshold is appended to a session that already has one event
- **THEN** exactly one row is inserted and no existing row is changed

#### Scenario: First event of a session registers it
- **WHEN** the first durable event of a session the journal does not know is appended
- **THEN** the journal registers the session and stores the event: two rows are inserted and no existing row is changed

#### Scenario: Relayed event of a known session changes one row
- **WHEN** a relayed durable event with a short payload is appended to a session that already has a relayed event
- **THEN** exactly one row is inserted and no existing row is changed

### Requirement: Write volume of a model step is bounded
A model step SHALL be committed in at most 6 transactions when it consists of: an awaited attempt start, a request start, three streamed deltas, an awaited attempt settlement, a request end, one stored assistant message with its stored-message event, two tool calls that each produce a start event and an end event, and one stored message holding both results, all within 50 ms of the request end.

#### Scenario: Reference model step commits at most six times
- **WHEN** a session performs the model step described above on a database file
- **THEN** the write-ahead log holds at most 6 commits for the step
- **AND** the journal holds its 9 durable events in production order and the history holds its 2 messages
