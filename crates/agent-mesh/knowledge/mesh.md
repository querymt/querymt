---
id: agent-mesh
title: The mesh package (querymt-agent-mesh)
description: How the mesh plugs into the agent runtime as extension factories, what the package owns (remote sessions, peers, node manager, access, invites, mesh control methods) and where its tests and fixtures come from.
tags: mesh, remote, peers, extension, libp2p, kameo
knowledge_paths: ["crates/agent-mesh/src/*.rs", "crates/agent-mesh/src/handle/*.rs", "crates/agent-mesh/src/control/*.rs", "crates/agent-mesh/src/api/*.rs"]
knowledge_sources: ["crates/agent-mesh/src/lib.rs", "crates/agent-mesh/src/extension.rs", "crates/agent-mesh/src/node_manager.rs", "crates/agent-mesh/src/endpoints.rs", "crates/agent-mesh/src/peer_turn.rs", "crates/agent-mesh/src/mesh_provider.rs", "crates/agent-mesh/src/session_gateway.rs"]
---

# The mesh package

`querymt-agent-mesh` (lib `querymt_agent_mesh`) holds everything that lets agents on several
nodes use each other's sessions, providers and models. It was `agent/remote/` and a set of
`agent/handle/`, `control/` and `api/` files of `querymt-agent-runtime`; the runtime has no
`remote` feature and no `libp2p` dependency any more. Log and tracing targets start with
`querymt_agent_mesh::`.

## How it plugs in

- `crates/agent-mesh/src/extension.rs` returns two `ExtensionFactory` values from `factories()`:
  `Mesh` (the `querymt/mesh/*` methods, the model source, the endpoints, the session
  observer, the disconnect task and the shutdown hook that clears the mesh) and
  `RemoteSessions` (the `querymt/remote/*` methods). The composition root (`crates/agent/src/lib.rs`,
  `extensions()`) lists them first, before the scheduler. A runtime composed with them gets the
  mesh's `MemberInstaller` (`MeshMember`): every member it derives is composed with the mesh's
  extensions (without the installer) and, once built, joins the mesh the runtime holds then.
  `set_mesh` / `clear_mesh` do the runtime itself, then its built members (`local_members()`).
- The mesh is reached from a handle through the kernel's `RuntimeState`
  (`Mesh::of(handle)`), a type-keyed map shared by the handle and the extension environment.
  Tests build a handle with `handle_with_mesh(config)`.
- The runtime talks to the mesh only through ports in `crates/agent-runtime/src/extension/`
  (`EndpointResolver`, `SessionEndpoint`, `ProviderRoute`, `ModelSource`, `TurnPrincipal`,
  `DelegationPeers`, `SessionObserver`). The mesh's inherent methods on kernel types are
  extension traits (`RemoteMeshExt`, `ExtMeshInternalExt`, `SessionProviderMeshExt`, ...): import the
  trait (`as _`) to call them.

## What it owns

- Peers and sessions: `node_manager.rs` (the per-node actor that creates, resumes, lists and
  stops sessions for peers), `session_gateway.rs` (the owner's side of a remote session),
  `actor_ref.rs` and `attachments.rs` (the attaching side), `event_relay.rs`, `event_backfill.rs`
  and `event_forwarder.rs` (history transfer and live events), `session_exports.rs`.
- Access and authority: `peer_turn.rs` (a turn run for a peer under its grant), `admission.rs`,
  `endpoints.rs` (`MeshEndpoints`, the `EndpointResolver`), `scope.rs`, `identity.rs`, `invite.rs`.
- Providers and models: `mesh_provider.rs`, `provider_host_backend.rs`, `model_source.rs`,
  `model_enumerator.rs`, `provider_catalog_backend.rs`.
- Routing for delegation: `peer_routing.rs` (the routing actor and the two routing tools in
  `builtin_tools/`).
- Control surface: `control/mesh.rs`, `control/remote.rs`, `api/mesh.rs`.

## Locks and ordering

`RemoteState::attachments()` is a non-reentrant `parking_lot` mutex: take it after the registry
lock and never re-enter it. The mesh shutdown runs after the members and the delegation
service have stopped (a runtime shutdown hook, not `Extension::stop`).

## Tests

Tests of mesh behaviour that need a kernel fixture live here and use the fixtures that the runtime
exports under its `test-support` feature (`session_actor::fixtures`, `execution::harness`,
`delegation::root_tests`, `capabilities_baseline_tests`, `test_utils`). `*_mesh_tests.rs` are the
tests that moved out of the runtime's test modules. One process holds one mesh (kameo has one
global swarm), so the tests are run with nextest (`cargo t-mesh`). The capabilities golden tests
of builds "a" and "b" (`capabilities_mesh_tests.rs`) compare against
`openspec/changes/split-runtime-into-kernel-and-extensions/baseline/capabilities/`.
