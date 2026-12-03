# Spec Delta

## ADDED Requirements

### Requirement: Chunked transfer is the only history transfer between nodes
A session owner SHALL serve its events to other nodes only through chunked transfer. The attaching agent SHALL use chunked requests for every read of a remote session's events, including the check that it may read the history and the repair of a gap in the live relay.

#### Scenario: Paged history request from another node
- **WHEN** a node sends a session owner the removed paged history request
- **THEN** the owner answers "unknown message" and returns no events

#### Scenario: Gap in the live relay
- **WHEN** the attaching agent detects a gap in the events relayed live for a remote session
- **THEN** it fetches the missing events with a chunked request

### Requirement: Owner history rewrites are detected
When the owner of a session changes its history other than by appending, such as after an undo, the attaching agent SHALL detect the change on its next sync and SHALL replace the affected part of its local copy before answering a load.

#### Scenario: Undo on the owner
- **WHEN** turns are undone on the owner and the session is then reopened from another node
- **THEN** the undone turns do not appear in the load response

## MODIFIED Requirements

### Requirement: Each remote event transferred once
When a remote session is loaded or attached, including the client connection subscribing to it, the attaching agent SHALL transfer each event from the owner at most once and SHALL build every response from its local copy of the session's events. An event MAY be transferred again only to repair a detected gap or after the owner's history was rewritten. Concurrent fetches that cover the same range SHALL NOT both transfer it.

#### Scenario: First open of a remote session
- **WHEN** a remote session with 4,000 events is opened for the first time, through session load or through remote attach
- **THEN** each of those events crosses the mesh exactly once during the open

#### Scenario: Overlapping fetches
- **WHEN** an older-history request needs a range that the background fill is about to transfer
- **THEN** the events in that range cross the mesh once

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

## REMOVED Requirements

### Requirement: Rewritten owner history is detected
**Reason**: The requirement covered two kinds of owner, and its scenario "Undo on an older owner" described the full paged replacement for owners without chunked transfer, which no longer exist. A modified requirement cannot drop a scenario, so it is replaced by `Owner history rewrites are detected`.
**Migration**: None for users. The behaviour for owners with chunked transfer is unchanged and is now the only behaviour.

### Requirement: Older owners remain supported
**Reason**: All mesh nodes are upgraded together. The paged fallback also misread a stale reference as an owner without chunked transfer, and then replaced the local copy with a full transfer on every sync for the rest of the process.
**Migration**: Run a build with chunked transfer on every node. An owner that does not serve chunked requests now fails the load with the incompatible-build error defined in `mesh-actor-references`.
