# Spec Delta

## ADDED Requirements

### Requirement: Grouping delay of a durable event is bounded
QueryMT SHALL persist and deliver a durable event whose producer does not wait for it no later than 50 ms after it was produced, plus the time the storage write takes, even when no other event follows it. Production order SHALL be kept: an event produced after it is delivered after it.

#### Scenario: Lone durable event is delivered when the window ends
- **WHEN** a session produces one durable event that no producer waits for and nothing else
- **THEN** attached connections have not received it 49 ms after it was produced
- **AND** they receive it once 50 ms have passed and the write has completed

#### Scenario: Live event after a waiting durable event keeps its place
- **WHEN** a session produces a durable event that no producer waits for and, 1 ms later, a live runtime-state event
- **THEN** attached connections receive the durable event first and the runtime-state event second, both no later than 50 ms plus the write time after the durable event was produced

### Requirement: Streamed model output does not wait for the grouping window
QueryMT SHALL NOT hold a streamed message delta or thinking delta for the grouping window. When such a delta is produced while an earlier durable event of the session is waiting to be grouped, that event SHALL be persisted at once and the delta delivered after it.

#### Scenario: Delta after a waiting durable event is delivered at once
- **WHEN** a session produces a durable event that no producer waits for and, 1 ms later, a message delta
- **THEN** the durable event is persisted without waiting for the rest of the 50 ms
- **AND** attached connections receive the durable event and then the delta before 50 ms have passed

#### Scenario: Thinking delta ends the window too
- **WHEN** a session produces a durable event that no producer waits for and, 1 ms later, a thinking delta
- **THEN** attached connections receive the durable event and then the thinking delta before 50 ms have passed

### Requirement: A journal read reflects events produced before it
A read of a locally hosted session's journal on behalf of a client (session load, history page, preview, export) SHALL include every durable event the session produced before the read began, including events that were still waiting to be grouped. This SHALL NOT apply to recovery reads of a lagging connection, which read only events that were already published.

#### Scenario: Session loaded right after an event
- **WHEN** a session produces a durable event that no producer waits for and a client loads the session 1 ms later
- **THEN** the loaded history contains that event

#### Scenario: Export right after an event
- **WHEN** a session produces a durable event that no producer waits for and the session is exported 1 ms later
- **THEN** the export contains that event

#### Scenario: Read of a session with no live stream is not delayed
- **WHEN** a client loads a session that has no running event stream in this process
- **THEN** the journal is read without waiting for any event
