# remote-session-sync Specification

## Purpose
Defines how a remote session's events reach the attaching agent: each event crosses the mesh once in bounded chunks, the local copy keeps the owner's order and stays consistent with it, reopening fetches only new events, and load-time requests do not wait on each other.

## Requirements

### Requirement: Chunked event transfer
The owner of a session SHALL serve its events in chunks of at most 5,000 events and at most 4 MiB of encoded data, in either direction from a given position. Each chunk SHALL contain at least one event when events remain, and SHALL report the stream tip and whether more events remain.

#### Scenario: Typical session in one request
- **WHEN** an attaching agent requests the events of a session with 3,000 events totalling 2 MiB
- **THEN** the owner returns all events in one chunk and reports that no more events remain

#### Scenario: Byte cap splits the transfer
- **WHEN** the requested events exceed 4 MiB
- **THEN** the owner returns a chunk of at most 4 MiB and reports that more events remain

#### Scenario: Single oversized event
- **WHEN** the next event alone exceeds 4 MiB
- **THEN** the owner returns a chunk containing that event, so the transfer still advances

### Requirement: Chunked transfer is the only history transfer between nodes
A session owner SHALL serve its events to other nodes only through chunked transfer. The attaching agent SHALL use chunked requests for every read of a remote session's events, including the check that it may read the history and the repair of a gap in the live relay.

#### Scenario: Paged history request from another node
- **WHEN** a node sends a session owner the removed paged history request
- **THEN** the owner answers "unknown message" and returns no events

#### Scenario: Gap in the live relay
- **WHEN** the attaching agent detects a gap in the events relayed live for a remote session
- **THEN** it fetches the missing events with a chunked request

### Requirement: Each remote event transferred once
When a remote session is loaded or attached, including the client connection subscribing to it, the attaching agent SHALL transfer each event from the owner at most once and SHALL build every response from its local copy of the session's events. An event MAY be transferred again only to repair a detected gap or after the owner's history was rewritten. Concurrent fetches that cover the same range SHALL NOT both transfer it.

#### Scenario: First open of a remote session
- **WHEN** a remote session with 4,000 events is opened for the first time, through session load or through remote attach
- **THEN** each of those events crosses the mesh exactly once during the open

#### Scenario: Overlapping fetches
- **WHEN** an older-history request needs a range that the background fill is about to transfer
- **THEN** the events in that range cross the mesh once

### Requirement: Local copy follows the owner's order
Reads of a remote session's local copy SHALL order events by their position in the owner's history, not by the order in which they arrived. A read SHALL NOT present a range as complete while it contains events that have not been transferred.

#### Scenario: Recent events arrive first
- **WHEN** the recent window of a remote session was transferred before its older events
- **THEN** every load and older-history response lists events in the owner's order

#### Scenario: Interrupted background fill
- **WHEN** older history is requested for a range that an interrupted fill left incomplete
- **THEN** the attaching agent transfers the missing events before answering, and does not return the range with a gap

### Requirement: Historical events are not delivered as live updates
Events transferred to fill a remote session's history SHALL NOT be delivered to connected clients as live session updates. Events relayed live, and events recovered to repair a gap in the live relay, SHALL be delivered.

#### Scenario: Background fill while a client is connected
- **WHEN** the attaching agent fills older history while a client is connected to the session
- **THEN** the client receives no session updates for those events

### Requirement: Recent events transferred first
On the first open of a remote session with a load window, the attaching agent SHALL fetch the most recent events before older ones, and SHALL answer the load as soon as the recent window is available locally.

#### Scenario: Long remote session
- **WHEN** a remote session with 50,000 events is opened for the first time with a load window
- **THEN** the load response is returned after the recent window has been transferred, without waiting for the older events

### Requirement: Incremental transfer on reopen
When a remote session is reopened, the attaching agent SHALL transfer only events newer than those it already holds locally, and the load response SHALL include them, whether or not an existing attachment is reused. A load through a reused attachment SHALL establish that the owner permits the history read with the same request that fetches the newer events.

#### Scenario: Reopening after new activity
- **WHEN** a remote session that was previously synced has gained 30 events since, and is reopened
- **THEN** only those 30 events cross the mesh

#### Scenario: Reopening without new activity
- **WHEN** a previously synced remote session has no new events and is reopened
- **THEN** no history events cross the mesh

#### Scenario: Reopening while still attached
- **WHEN** a remote session is reopened while its attachment is still active, and the owner has gained events
- **THEN** the load response includes those events

#### Scenario: Reopening while attached asks the owner once
- **WHEN** a remote session is reopened while its attachment is still active, and the owner has no new events
- **THEN** the attaching agent sends the owner exactly one history request for that load

#### Scenario: Owner denies history on a reused attachment
- **WHEN** a remote session is reopened through an active attachment after the owner withdrew the peer's session access
- **THEN** the load fails with an access error and is not answered from the local copy

### Requirement: Owner history rewrites are detected
When the owner of a session changes its history other than by appending, such as after an undo, the attaching agent SHALL detect the change on its next sync and SHALL replace the affected part of its local copy before answering a load.

#### Scenario: Undo on the owner
- **WHEN** turns are undone on the owner and the session is then reopened from another node
- **THEN** the undone turns do not appear in the load response

### Requirement: Older history available from the attaching agent
An older-history request for a remote session SHALL be answered from the attaching agent's local copy, transferring any part of the requested range that is not yet local.

#### Scenario: Range not yet synced
- **WHEN** older history is requested for a range of a remote session that has not been transferred yet
- **THEN** the attaching agent transfers that range from the owner and returns it, and later requests for the same range use the local copy

### Requirement: Load-time requests run concurrently
After a remote session is connected, the attaching agent SHALL obtain the session snapshot, runtime status, profile and configuration options concurrently. A failure or timeout of the runtime status, profile or configuration request SHALL NOT fail the load.

#### Scenario: Slow profile lookup
- **WHEN** the profile lookup takes 3 seconds and the other requests take 200 ms
- **THEN** the load completes in about 3 seconds, not the sum of all request times

#### Scenario: Configuration unavailable
- **WHEN** the configuration options request fails
- **THEN** the load still succeeds without configuration options

#### Scenario: Runtime status unavailable
- **WHEN** the runtime status request fails
- **THEN** the load still succeeds without runtime status

### Requirement: Incomplete transfer is reported, not hidden
If the attaching agent cannot transfer the events required for a load within the load's transfer budget, the load SHALL fail with a typed error identifying the remote transfer and marked retryable, and SHALL NOT return a response that omits events within the requested window.

#### Scenario: Owner becomes unreachable mid-transfer
- **WHEN** the owner stops responding before the recent window has been transferred
- **THEN** the load fails with a remote-transfer error instead of returning partial history, and the error is marked retryable

#### Scenario: Owner offline, window already local
- **WHEN** the owner is unreachable and the requested window was already transferred in full
- **THEN** the load succeeds from the local copy and is marked as possibly out of date
