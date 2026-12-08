# Spec Delta

## Purpose

Defines the ACP methods a client uses to act on a mesh invite it received and to leave a mesh it joined: previewing an invite without side effects, joining it, and leaving. It lets any client, not only the command line, take part in a mesh.

## ADDED Requirements

### Requirement: Clients discover the join and leave methods
`querymt/capabilities` SHALL list `querymt/mesh/inspectInvite` and `querymt/mesh/leave` in its methods exactly when the agent is built with remote support, in addition to the already advertised `querymt/mesh/join`. A client SHALL treat an unlisted method as unsupported and not call it.

#### Scenario: Remote-enabled agent
- **GIVEN** an agent built with remote support
- **WHEN** a client reads `querymt/capabilities`
- **THEN** the methods include `querymt/mesh/join`, `querymt/mesh/inspectInvite` and `querymt/mesh/leave`

#### Scenario: Agent without remote support
- **GIVEN** an agent built without remote support
- **WHEN** a client reads `querymt/capabilities`
- **THEN** none of the three methods is listed

### Requirement: Inspect an invite without joining
`querymt/mesh/inspectInvite` SHALL accept `{ invite }` (a `qmt://mesh/join/…` URL or its bare token) and return the mesh name (or null), the inviting peer ID, the expiry as epoch seconds (0 for none), whether the invite is expired, and whether this agent is already in that mesh. It SHALL verify the invite's signature and SHALL have no side effect: it SHALL NOT dial the inviter, consume a use, change membership, or require mesh to be running.

#### Scenario: Preview with mesh off
- **GIVEN** an agent running without mesh
- **WHEN** a client calls `querymt/mesh/inspectInvite` with a valid link
- **THEN** the result carries the mesh name, inviter peer ID and expiry, `expired: false` and `already_joined: false`, and the agent's mesh state is unchanged

#### Scenario: Already joined
- **GIVEN** an agent that already joined the mesh the invite belongs to
- **WHEN** a client inspects that invite
- **THEN** the result has `already_joined: true`

#### Scenario: Expired invite is reported, not rejected
- **GIVEN** a validly signed invite past its expiry
- **WHEN** a client inspects it
- **THEN** the call succeeds with `expired: true`

#### Scenario: Malformed or forged invite
- **WHEN** a client inspects text that is not an invite, or an invite whose signature does not verify
- **THEN** the call fails with an invalid-params error whose data names the reason, and nothing changes

### Requirement: Join keeps its result and is idempotent
`querymt/mesh/join` SHALL keep its result (`joined`, `peer_id`, `mesh_id`, `mesh_name`, `inviter_peer_id`, `already_joined`) and its `querymt/mesh/joined` notification. Joining a mesh already joined SHALL succeed with `already_joined: true` and send no second notification. A join of a mesh SHALL wait for a join of the same mesh still in flight and then answer from its outcome, so it never spends the invite a second time.

#### Scenario: Join twice
- **GIVEN** an agent that joined a mesh
- **WHEN** a client joins with the same invite again
- **THEN** the result has `already_joined: true` and no `querymt/mesh/joined` notification is sent for the second call

#### Scenario: Join again while the first join runs
- **GIVEN** a join of a mesh that is still being admitted (its client timed out and asks again)
- **WHEN** a client joins the same mesh
- **THEN** the second join waits for the first and, once it was admitted, answers `already_joined: true` without asking the inviter again

### Requirement: Joined meshes keep their name
The agent SHALL keep the invite's mesh name with the membership, and `querymt/mesh/status` SHALL report it as the scope's optional `name`.

#### Scenario: The status names the mesh
- **GIVEN** an agent whose saved membership of a mesh came from an invite named `studio`
- **WHEN** a client reads `querymt/mesh/status`
- **THEN** the mesh's scope has `name: "studio"`

### Requirement: Join failures carry a reason
When joining fails, `querymt/mesh/join` SHALL return an error whose data carries a machine-readable `reason` of `inviter_unreachable`, `invite_revoked`, `invite_consumed`, `invite_expired`, `mesh_not_running` or `other`, together with the human-readable message.

#### Scenario: Inviter unreachable
- **GIVEN** an agent with mesh on and a valid invite whose inviter is offline
- **WHEN** a client calls `querymt/mesh/join`
- **THEN** the call fails with reason `inviter_unreachable` and the agent is not a member of the mesh

#### Scenario: Revoked invite
- **GIVEN** a valid invite that the inviter has revoked
- **WHEN** a client calls `querymt/mesh/join`
- **THEN** the call fails with reason `invite_revoked`

#### Scenario: Mesh not running
- **GIVEN** an agent running without mesh
- **WHEN** a client calls `querymt/mesh/join`
- **THEN** the call fails with reason `mesh_not_running`

### Requirement: Leave a joined mesh
`querymt/mesh/leave` SHALL accept `{ mesh_id }` and stop this agent's membership in that mesh: its peers from that mesh SHALL no longer be listed by `querymt/mesh/nodes`, and the membership SHALL NOT be restored by a restart. It SHALL return `left: true`, or `left: false` when the agent was not a member. It SHALL NOT remove meshes the agent hosts or other joined meshes, and SHALL NOT revoke invites it issued.

#### Scenario: Leave one of two meshes
- **GIVEN** an agent that joined meshes A and B
- **WHEN** a client leaves A
- **THEN** the result is `left: true`, peers that belong only to A disappear from `querymt/mesh/nodes`, peers of B remain, and a restart keeps the agent out of A

#### Scenario: Leave a mesh never joined
- **WHEN** a client leaves a `mesh_id` the agent is not a member of
- **THEN** the result is `left: false` and nothing changes

### Requirement: Clients are told about a leave
After a leave, the agent SHALL send `querymt/mesh/left` `{ peer_id, mesh_id }` (this node and the left mesh, the counterpart of `querymt/mesh/joined`) to every connected client, and `querymt/capabilities` SHALL list it in its notifications.

#### Scenario: Listeners are told
- **GIVEN** a second connected client
- **WHEN** the first client leaves a mesh
- **THEN** the second client receives `querymt/mesh/left` naming the mesh

### Requirement: Leaving lets go of the mesh's peers
When `querymt/mesh/leave` returns `left: true` without `unconfirmed: true`, the left mesh's peers SHALL already be gone from `querymt/mesh/nodes`, also while a connection to them is open or they publish under another scope. The agent SHALL close its connections to peers that no other joined mesh or route keeps, and SHALL withdraw what it published under the left mesh.

#### Scenario: The inviter stays connected
- **GIVEN** an agent with LAN and iroh transports that joined mesh A, whose inviter also publishes under the LAN scope
- **WHEN** a client leaves A and lists `querymt/mesh/nodes` right after
- **THEN** the inviter is not listed, and the agent no longer holds a connection to it unless another mesh or a LAN route keeps one

### Requirement: An unconfirmed leave is reported
When the runtime does not confirm in time that it dropped the left mesh's routes and connections, `querymt/mesh/leave` SHALL still save and announce the leave, and SHALL return `unconfirmed: true` with `left: true`.

#### Scenario: The swarm does not answer
- **GIVEN** an agent that joined mesh A, whose mesh runtime never acknowledges the teardown
- **WHEN** a client leaves A
- **THEN** the reply has `left: true` and `unconfirmed: true`, A stays left after a restart, and `querymt/mesh/left` is sent

### Requirement: Leave can forget saved sharing
`querymt/mesh/leave` SHALL accept `forget_peers: true`, which also removes the saved sharing of the peers that belong only to the left mesh and are not reachable another way, and SHALL name them in `forgotten_peers`. `querymt/capabilities` SHALL advertise this with `features.mesh_leave_forget`.

#### Scenario: Leave and forget sharing
- **GIVEN** an agent that joined meshes A and B, with saved sharing for a peer only in A and for a peer in both
- **WHEN** a client leaves A with `forget_peers: true`
- **THEN** `forgotten_peers` names the peer only in A, its saved sharing is gone, and the peer in both keeps its sharing

### Requirement: Forgetting is checked, reported and retried
Whether a peer still belongs only to left meshes SHALL be decided in the same step as removing its sharing, so a join that lists it meanwhile keeps it. Peers whose sharing could not be removed SHALL be named in `failed_peers` (the leave itself stands), and leaving the same mesh again with `forget_peers: true` SHALL retry them.

#### Scenario: Forgetting is retried
- **GIVEN** an agent that left mesh A with `forget_peers: true`, and a peer only in A whose sharing could not be removed
- **WHEN** a client leaves A again with `forget_peers: true`
- **THEN** the reply has `left: false`, the peer's sharing is removed and named in `forgotten_peers`, and peers forgotten before are not named again

### Requirement: Admission names only the mesh's members
An admission answer SHALL name as `existing_peers` only the peers the admitting node knows through that mesh, and a joining node SHALL save as the mesh's peers only those and the inviter: never its other routed peers (LAN, other meshes).

#### Scenario: A LAN peer is not a member
- **GIVEN** a node that reaches a peer on the LAN and joins mesh A
- **WHEN** the admission completes
- **THEN** the LAN peer is not saved as a peer of A, and leaving A with `forget_peers: true` does not touch its sharing
