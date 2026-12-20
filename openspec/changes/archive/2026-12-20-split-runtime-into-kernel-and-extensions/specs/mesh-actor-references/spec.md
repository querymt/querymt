# Spec Delta

## ADDED Requirements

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

## MODIFIED Requirements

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
