# mesh-sharing-protocol Specification

## Purpose

Defines the single protocol and single mode of a QueryMT mesh node: every node enforces peer access, serves protected requests in one wire format, and reports a peer that cannot use it as incompatible.

## Requirements

### Requirement: Every mesh node enforces peer access
A mesh node SHALL decide every protected inbound request by the sender's effective grant, however the node was started: by the agent, through the Rust library or through the Python binding. No start option SHALL produce a node that serves protected requests without a grant. A node started without a policy file SHALL keep grants in memory, begin with none, and lose them when it stops.

#### Scenario: Provider shared from a library node without grants
- **WHEN** a node started through the Rust library without a policy file shares a provider, and a connected peer without a grant or host default requests a chat from it
- **THEN** the request is refused with an access error and no upstream provider request is made

#### Scenario: In-memory grants do not survive a restart
- **WHEN** a node started without a policy file is stopped and started again
- **THEN** it holds no saved grants, and no file was written for them

#### Scenario: Node with a policy file
- **WHEN** a node is started with a policy file that holds a grant for a peer
- **THEN** that peer's requests are decided by the saved grant, as before

### Requirement: Protected requests use one protocol
A node SHALL send and serve protected requests only in the sharing protocol. It SHALL NOT serve a protected request in the removed legacy format, whatever the sender's grant, and SHALL NOT send a request in that format after any failure.

#### Scenario: Peer that speaks only the removed protocol
- **WHEN** a peer with Full access sends a session or provider request in the removed legacy format
- **THEN** the node does not run any handler for it and returns no protected data

#### Scenario: Request to a peer without the sharing protocol
- **WHEN** a node sends a protected request to a peer that does not support the sharing protocol
- **THEN** the request fails with an error stating that the peer's node must run a compatible build
- **AND** no request in another format is sent

#### Scenario: Denied request is not repeated in another format
- **WHEN** a peer refuses a protected request for lack of access
- **THEN** the caller receives the access error and sends no further request for that call

### Requirement: Grants apply the same way to every peer
The resources a grant permits SHALL NOT depend on how the peer connected or which build it runs. A peer with a Custom grant SHALL be able to use exactly what that grant lists, and a peer with Full access everything the node shares.

#### Scenario: Custom grant for a provider-only client
- **WHEN** a Python client started without a policy file requests a model that the host's Custom grant for that client lists
- **THEN** the request is served and counted against that grant's quotas

#### Scenario: Model outside a Custom grant
- **WHEN** the same client requests a model the Custom grant does not list
- **THEN** the request is refused with an access error

### Requirement: Peer access reports have no legacy status
The peer access report returned by `querymt/mesh/getPeerAccess` SHALL describe what a peer shares with this node as one of `granted`, `denied`, `unavailable` or `incompatible`. It SHALL NOT report `legacy`. A peer that does not support the sharing protocol SHALL be reported as `incompatible`.

#### Scenario: Peer on an incompatible build in the access report
- **WHEN** a client calls `querymt/mesh/getPeerAccess` for a connected peer that does not support the sharing protocol
- **THEN** the report's incoming status is `incompatible`

#### Scenario: Unreachable peer in the access report
- **WHEN** a client calls `querymt/mesh/getPeerAccess` for a peer that cannot be reached
- **THEN** the report's incoming status is `unavailable`

### Requirement: Python mesh runtime enforces peer access
`querymt.MeshRuntime.lan()` SHALL always start a node that enforces peer access. Its keyword `peer_access_store` (path, default `None`) selects a policy file; without it grants are kept in memory. Its keyword `lan_access` (`"none"` or `"full"`, default `"none"`) sets the access of peers connected from a private-network address that have no saved grant, and SHALL be accepted with or without `peer_access_store`. Any other `lan_access` value SHALL raise `ValueError` before a node is started.

#### Scenario: Python share with default arguments
- **WHEN** a script calls `MeshRuntime.lan()` and `share_provider(...)` with no access arguments, and a connected peer requests a shared model
- **THEN** the request is refused with an access error

#### Scenario: Python share on a trusted network
- **WHEN** a script calls `MeshRuntime.lan(lan_access="full")` without `peer_access_store` and shares a provider, and a peer connected from a private-network address requests a model in `allowed_models`
- **THEN** the request is served

#### Scenario: Python share with a policy file
- **WHEN** a script calls `MeshRuntime.lan(peer_access_store=path)` and a peer has a saved grant in that file
- **THEN** the peer's requests are decided by the saved grant, and the grant narrows but never widens `allowed_models`

#### Scenario: Invalid lan_access value
- **WHEN** a script calls `MeshRuntime.lan(lan_access="custom")`
- **THEN** `ValueError` is raised and no node is started

### Requirement: Peer schedules do not record a protocol
A schedule created by a peer SHALL record the host and the peer it was created for, and no protocol. A schedule saved with a protocol value, including `legacy`, SHALL load and SHALL be authorised when it becomes due by the creating peer's current grant.

#### Scenario: Schedule saved with a legacy origin
- **WHEN** a node starts with a stored schedule whose origin records protocol `legacy` for a peer that currently has a grant permitting sessions
- **THEN** the schedule loads and runs when due

#### Scenario: Schedule of a peer that lost access
- **WHEN** a stored peer schedule becomes due and its peer's current grant no longer permits sessions
- **THEN** the run is refused, as for any peer schedule
