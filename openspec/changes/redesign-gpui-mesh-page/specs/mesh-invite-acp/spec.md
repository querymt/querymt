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
`querymt/mesh/join` SHALL keep its result (`joined`, `peer_id`, `mesh_id`, `mesh_name`, `inviter_peer_id`, `already_joined`) and its `querymt/mesh/joined` notification. Joining a mesh already joined SHALL succeed with `already_joined: true` and send no second notification.

#### Scenario: Join twice
- **GIVEN** an agent that joined a mesh
- **WHEN** a client joins with the same invite again
- **THEN** the result has `already_joined: true` and no `querymt/mesh/joined` notification is sent for the second call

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
`querymt/mesh/leave` SHALL accept `{ mesh_id }` and stop this agent's membership in that mesh: its peers from that mesh SHALL no longer be listed by `querymt/mesh/nodes`, and the membership SHALL NOT be restored by a restart. It SHALL return `left: true`, or `left: false` when the agent was not a member. It SHALL NOT remove meshes the agent hosts or other joined meshes, SHALL NOT revoke invites it issued, and SHALL send `querymt/mesh/nodesChanged` after the change.

#### Scenario: Leave one of two meshes
- **GIVEN** an agent that joined meshes A and B
- **WHEN** a client leaves A
- **THEN** the result is `left: true`, peers that belong only to A disappear from `querymt/mesh/nodes`, peers of B remain, and a restart keeps the agent out of A

#### Scenario: Leave a mesh never joined
- **WHEN** a client leaves a `mesh_id` the agent is not a member of
- **THEN** the result is `left: false` and nothing changes

#### Scenario: Listeners are told
- **GIVEN** a second connected client
- **WHEN** the first client leaves a mesh
- **THEN** the second client receives `querymt/mesh/nodesChanged`
