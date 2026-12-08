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
The agent SHALL keep the invite's mesh name with the membership, and `querymt/mesh/status` SHALL report it as the scope's optional `name`. A membership saved without a name (by an older version) SHALL be reported with the name its mesh ID carries.

#### Scenario: The status names the mesh
- **GIVEN** an agent whose saved membership of a mesh came from an invite named `studio`
- **WHEN** a client reads `querymt/mesh/status`
- **THEN** the mesh's scope has `name: "studio"`

#### Scenario: A membership saved without its name
- **GIVEN** an agent whose saved membership of mesh `<inviter>:studio` has no saved name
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

### Requirement: The leave reply says what this call did
`left: false` SHALL mean that the call did not leave a mesh; a retry of the forgetting may still name `forgotten_peers`. `unconfirmed` SHALL report only the missing acknowledgement of the runtime: undoing a mesh the runtime holds without a saved membership may return it too, with no membership changed.

#### Scenario: Leaving a left mesh again
- **GIVEN** an agent that left mesh A, with a peer whose sharing could not be forgotten
- **WHEN** a client leaves A again with `forget_peers: true`
- **THEN** the reply has `left: false` and names the peer in `forgotten_peers`, and no `querymt/mesh/left` is sent

### Requirement: Leave can forget saved sharing
`querymt/mesh/leave` SHALL accept `forget_peers: true`, which also removes the saved sharing of the peers that belong only to the left mesh and are not reachable another way, and SHALL name them in `forgotten_peers`. Membership SHALL be established from evidence of that mesh (the inviter, peers it admitted, peers named at admission or routed in its scope); a peer only an older saved peer list names keeps its sharing. `querymt/capabilities` SHALL advertise this with `features.mesh_leave_forget`.

#### Scenario: Leave and forget sharing
- **GIVEN** an agent that joined meshes A and B, with saved sharing for a peer only in A and for a peer in both
- **WHEN** a client leaves A with `forget_peers: true`
- **THEN** `forgotten_peers` names the peer only in A, its saved sharing is gone, and the peer in both keeps its sharing

### Requirement: Forgetting is checked, reported and retried by the agent
Whether a peer still belongs only to left meshes SHALL be decided in the same step as removing its sharing, so a join that lists it meanwhile keeps it. The intent to forget SHALL be saved with the leave, in the same write, and SHALL be saved before any sharing is removed: leaving a left mesh again with `forget_peers: true` whose intent cannot be saved SHALL remove nothing and fail, and the earlier leave stands. Peers whose sharing could not be removed SHALL be named in `failed_peers` (the leave itself stands), and the agent SHALL retry them when it starts, until none is left; a join SHALL never resume forgetting, and a rejoin of the mesh SHALL cancel the retry. Leaving the same mesh again with `forget_peers: true` SHALL retry them at once. No client state SHALL be needed for the retry.

#### Scenario: Forgetting is retried
- **GIVEN** an agent that left mesh A with `forget_peers: true`, and a peer only in A whose sharing could not be removed
- **WHEN** the agent starts again
- **THEN** the peer's sharing is removed without a call from any client

#### Scenario: A rejoin cancels the retry
- **GIVEN** an agent that left mesh A with `forget_peers: true`, with a removal still to retry
- **WHEN** the agent joins A again before it restarts
- **THEN** the join removes no sharing, and the restart does not forget A's peers

### Requirement: A route of the left mesh does not hold back forgetting
A route of the left mesh itself SHALL NOT count as another way to reach a peer: a peer routed only through it (its teardown not applied yet) SHALL be forgotten with the leave.

#### Scenario: The teardown is still pending
- **GIVEN** an agent leaving mesh A with `forget_peers: true`, whose runtime has not yet dropped A's route to a peer only in A
- **WHEN** the reply comes
- **THEN** the peer's sharing is removed and named in `forgotten_peers`

### Requirement: Admission names only the mesh's members
An admission answer SHALL name as `existing_peers` only the peers the admitting node knows through that mesh, and a joining node SHALL save as the mesh's peers only those and the inviter: never its other routed peers (LAN, other meshes). Because another node's answer cannot be verified (an older inviter names every peer it knows), a peer this node has ever reached over the LAN SHALL never have its sharing forgotten by a leave, whatever mesh named it. That record SHALL be kept in memory when its save fails, and saved before any forgetting, so a forgetting resumed after a restart still knows the peer. A left mesh SHALL record no further members after its leave: the peers routed in it at the leave are saved with the leave.

#### Scenario: A LAN peer is not a member
- **GIVEN** a node that reaches a peer on the LAN and joins mesh A
- **WHEN** the admission completes
- **THEN** the LAN peer is not saved as a peer of A, and leaving A with `forget_peers: true` does not touch its sharing, nor that of a peer only an older saved peer list of A names

#### Scenario: An inviter names a LAN peer
- **GIVEN** a node that has reached peer P over the LAN, and joined mesh A through an inviter that named P among A's peers
- **WHEN** the node leaves A with `forget_peers: true`
- **THEN** P keeps its sharing

### Requirement: A left mesh stays left at start
At start, a configured mesh with a saved membership that is not active SHALL NOT be restored: its inviter is not dialed, no reconnect route is kept and nothing is published in it, whichever invite the configuration names. Only an explicit join SHALL bring it back. A configured mesh with no saved membership SHALL be joined as a first-time configuration.

#### Scenario: The configuration names an older invite
- **GIVEN** an agent configured with invite X of mesh A, which joined A again later with invite Y and then left A
- **WHEN** the agent starts
- **THEN** A is not restored and is not listed in `querymt/mesh/status`

### Requirement: Membership changes run to completion
A join or leave SHALL run to completion once started, whether or not its caller keeps waiting, and SHALL hold the mesh's gate throughout, so no other join or leave of that mesh interleaves with it. An admission SHALL run in a task of its own for every caller (the ACP join and the command-line join alike): the scope it joins early is kept exactly when its membership is saved. Whether the agent is published in a mesh SHALL be read from the mesh runtime's registrations, not from a separate record, so a join of a mesh joined already publishes whatever is missing, and holds the mesh again from its saved peers without asking the inviter. When the inviter accepted an admission but the membership could not be saved, the accepted membership SHALL be kept (inactive) until the agent restarts, and a retry SHALL save it without asking the inviter again.

#### Scenario: The save of an accepted admission fails
- **GIVEN** an inviter that accepted a single-use invite, and a membership save that failed
- **WHEN** the join is retried with the same invite before the agent restarts, while neither the invite nor the accepted admission has expired
- **THEN** the membership is saved without a second admission request. When the invite expired before the retry, the retry fails locally as expired, without contacting the inviter; when only the accepted admission expired, it is dropped and the invite is asked again, which a used-up single-use invite refuses; so does any retry after a restart. Each of these needs a new invite
