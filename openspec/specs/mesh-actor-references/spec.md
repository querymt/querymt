# mesh-actor-references Specification

## Purpose

Defines what a mesh node answers when a peer uses a reference that no longer denotes the addressed actor, how the holder of a stale session attachment recovers, and how an incompatible build is reported.

## Requirements

### Requirement: A stale reference is refused as not running
A node that routes requests through the mesh ingress (every node with access policy) SHALL refuse a mesh request whose reference does not denote a currently exported actor of the kind the request names, with the same "actor not running" failure it gives for a reference it does not know. The failure SHALL state that the request was not delivered, and no handler SHALL run. The node SHALL NOT log this refusal at warning level.

#### Scenario: Reference reused by an actor of another kind
- **WHEN** a node restarts, and a peer sends a session request to a reference that the restarted node has since given to a provider stream receiver
- **THEN** the node answers "actor not running" with delivery "not delivered"
- **AND** no handler of the stream receiver runs

#### Scenario: Reference unknown after a restart
- **WHEN** a peer sends a request to a reference that the restarted node has not given to any actor
- **THEN** the node answers "actor not running" with delivery "not delivered"

#### Scenario: Unknown message for a live actor
- **WHEN** a peer sends a request naming the right actor kind and a message that actor does not serve
- **THEN** the node answers "unknown message", and logs the refusal at warning level

### Requirement: Session requests name their session
Every mesh request to a session SHALL carry the id of the session it is meant for. The owner SHALL refuse a request whose session id differs from the session the addressed reference serves, with "actor not running" and delivery "not delivered", and SHALL NOT apply any effect of the request. A request that carries no session id SHALL be refused and SHALL NOT reach any session handler.

#### Scenario: Reference reused by another session
- **WHEN** a session owner restarts, and a peer sends a cancel request for session A to a reference that now belongs to session B
- **THEN** the owner answers "actor not running" with delivery "not delivered"
- **AND** the run of session B is not cancelled

#### Scenario: Mode change aimed at another session
- **WHEN** a peer sends a mode change for session A to a reference that now belongs to session B
- **THEN** the mode of session B is unchanged

#### Scenario: Request for the session the actor serves
- **WHEN** a peer sends a request for session A to the reference of session A
- **THEN** the request is authorised and handled as before

#### Scenario: Session request without a session id
- **WHEN** a peer with Full access sends a session request that carries no session id
- **THEN** the node refuses the request and no session handler runs

### Requirement: A stale session attachment is replaced once
When a request through an existing attachment to a remote session fails as not delivered because the actor is not running, the attaching agent SHALL replace the attachment by resolving the session on its owner again, and SHALL repeat the request once on the replacement. Session loads and session operations SHALL recover this way. A second failure SHALL be returned to the caller.

#### Scenario: Session load after the owner restarted
- **WHEN** a session owner restarts, and an agent that still holds an attachment to one of its sessions loads that session
- **THEN** the load succeeds without restarting the attaching agent
- **AND** the response is built through a new attachment

#### Scenario: Mode change after the owner restarted
- **WHEN** a session owner restarts, and a mode change is sent through an attachment made before the restart
- **THEN** the mode change is applied to the same session through a new attachment

#### Scenario: Session no longer exists on the owner
- **WHEN** the attachment is stale and the owner no longer has the session
- **THEN** the request fails with the error of the failed replacement, and is not repeated again

### Requirement: Unverified attachments are checked on next use
When an attaching agent loses its connection to a session owner, it SHALL mark its attachments to that owner as unverified. Before the next load of, operation on, or client subscription to such a session, it SHALL confirm with the owner that the session is still served and that this attachment's live event delivery is still registered. It SHALL keep the attachment if both hold, and replace it otherwise. It SHALL NOT drop an attachment only because the connection was lost.

#### Scenario: Owner restarted while a session was attached
- **WHEN** the connection to the owner is lost because the owner restarted, and the session is then loaded
- **THEN** the attachment is replaced before the load is answered
- **AND** the load response includes the events the owner produced after the restart
- **AND** later events of the session reach connected clients as live updates

#### Scenario: Connection lost while the owner kept running
- **WHEN** the connection to the owner is lost and re-established, the owner still serves the session and still delivers its events to this attachment, and the session is then loaded
- **THEN** the attachment is kept
- **AND** only events newer than the local copy cross the mesh

#### Scenario: Owner stopped delivering events during the outage
- **WHEN** the owner still serves the session but has ended this attachment's event delivery, and the session is then used
- **THEN** the attachment is replaced, and later events reach connected clients as live updates

#### Scenario: Attachment not used after the outage
- **WHEN** the connection to the owner is lost and nothing uses the session afterwards
- **THEN** the attachment stays installed and unverified

### Requirement: A protocol mismatch means incompatible builds
A failure in which another node reports that it does not serve a requested message SHALL be reported to the caller as an incompatible-build error naming that node. The requesting node SHALL NOT retry the request, replace an attachment because of it, fall back to another request, or remember the node as lacking a feature.

#### Scenario: Owner on an incompatible build
- **WHEN** a session owner answers a history request with "unknown message"
- **THEN** the load fails with an error stating that the owner's node must run a compatible build
- **AND** no other history request is sent in its place

#### Scenario: Later request to the same node
- **WHEN** a request to a node failed with a protocol mismatch, and another request is made to that node
- **THEN** the second request is sent as it would be to any node

### Requirement: A session reference ends with its session
From the moment a session stops being served on its owner (it is unloaded, deleted, its runtime shuts down, or it fails), the owner SHALL refuse every later request through a reference to that session with "actor not running" and delivery "not delivered". This SHALL hold even while the owner has not yet withdrawn the reference's routes or published names. No handler SHALL run for such a request.

#### Scenario: Request after the session was unloaded
- **WHEN** an owner unloads a session, and a peer then sends a mode read through a reference it obtained while the session was loaded
- **THEN** the owner answers "actor not running" with delivery "not delivered"

#### Scenario: Request between the session stopping and its routes being withdrawn
- **WHEN** a session fails on its owner, and a peer's request arrives before the owner has withdrawn the session's routes
- **THEN** the owner answers "actor not running" with delivery "not delivered", and no handler runs

#### Scenario: Attachment check after the session stopped
- **WHEN** an attaching agent checks an unverified attachment whose session has stopped on the owner
- **THEN** the owner answers "actor not running", and the attaching agent replaces the attachment

#### Scenario: Session loaded again on the owner
- **WHEN** a session is unloaded and loaded again on its owner, and a peer uses the reference from before the unload
- **THEN** the owner answers "actor not running" with delivery "not delivered", and the peer's attachment is replaced once

### Requirement: Session messages from older builds are not served
A node SHALL answer a session request in the message form used before this change with "unknown message", and SHALL NOT decode or apply it. A node on a build from before this change is therefore reported as an incompatible build, in both directions.

#### Scenario: Older attaching agent, newer owner
- **WHEN** an attaching agent on a build from before this change sends a prompt to a session on an owner with this change
- **THEN** the owner answers "unknown message", and the prompt is not started

#### Scenario: Newer attaching agent, older owner
- **WHEN** an attaching agent with this change loads a session whose owner runs a build from before this change
- **THEN** the load fails with an error stating that the owner's node must run a compatible build, and the attachment is not replaced because of it

### Requirement: A session is served to peers whenever its node is in a mesh
A node SHALL serve a loaded session to authorised peers in every mesh scope the node is in, whether the session was loaded before or after the node joined that scope. When a node's mesh is replaced by another, the node SHALL refuse a reference obtained through the first mesh with "actor not running".

#### Scenario: Session loaded before the mesh was joined
- **WHEN** a session is loaded on a node that is in no mesh, and the node then joins a mesh
- **THEN** a peer with session access can look the session up and send it a request

#### Scenario: Scope joined later
- **WHEN** a node that is in one scope and has a loaded session joins a second scope
- **THEN** a peer in the second scope can look the session up, and the session's name in the first scope is not registered a second time

#### Scenario: Mesh replaced
- **WHEN** a node's mesh is replaced by another mesh while a session is loaded
- **THEN** a request through a reference from the first mesh is answered "actor not running", and the session can be looked up in the second mesh
