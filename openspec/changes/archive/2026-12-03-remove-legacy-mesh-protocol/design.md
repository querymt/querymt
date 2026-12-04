# Design

## Context

See proposal.md for motivation. This change builds on `reject-stale-mesh-references`, after which session requests already use only the sharing protocol and attachment liveness no longer relies on kameo links.

Current state:

- `crates/querymt-remote/src/mesh_runtime.rs` `bootstrap_with_ingress` builds a `MeshPolicy { router, store }` only when a policy store is given. `MeshHandle::policy` is `Option`, so `MeshHandle::inbound_router` and `quota_store` return `Option` and 14 call sites branch on it. `MeshHandle::sharing_enabled` is false without a store.
- Without a store, inbound requests reach kameo's own dispatch, which finds handlers through the `linkme` slices `REMOTE_ACTORS` and `REMOTE_MESSAGES`. With a store, kameo's inbound side is disabled (`mesh_ingress.rs` `Egress`, `OutboundOnly`) and two custom inbound protocols feed the router: `SharingWire` (the sharing protocol) and `LegacyWire` (`Inbound<Legacy>`, kameo's wire format, routed through `MeshIngress::handle_legacy`).
- Each remotely reachable message is therefore registered twice: a `remote_msg_impl!` entry (32 for `SessionActor` in `crates/agent-runtime/src/agent/remote/remote_actor_impl.rs`, more for the node manager, relay, provider host and stream router) and an `InboundRouter::register` call. kameo reads the slices only in its inbound path (`kameo-0.22.2/src/remote/messaging.rs`).
- Outbound requests select a protocol first: `MeshHandle::select_sharing_protocol` probes the peer and caches the answer in `known_sharing`; `request_timeout.rs` `with_sharing_protocol` then runs either the sharing ask or the kameo ask.
- `SharingProtocol` is an argument of access checks: `InboundAccess::permits`, `PeerGrant::allows_shell`, `allows_filesystem`, `allows_sessions`, `allows_model`, `PeerRequest::protocol`, quota reservations (`peer_access/quota.rs`), provider stream ownership (`provider_host_actor/streams.rs` `Owner::Peer(key, protocol)`), node info (`agent/remote/node_manager.rs`), admission (`agent/remote/admission.rs`) and schedules (`agent/session_actor.rs`, `agent-core` `SchedulePeerProtocol`).
- Users of the mode without a store: `crates/py/querymt-py/src/lib.rs` `PyMeshRuntime::lan` when `peer_access_store` is `None`; `crates/querymt-remote/examples/share_openai.rs`; `crates/agent-runtime/src/agent/remote/test_helpers.rs` `get_test_mesh`, which about 20 test modules share. The agent itself always starts with a store.

```mermaid
flowchart LR
    subgraph before
        OUT1["outbound ask"] --> SEL{"select protocol"}
        SEL -- sharing --> SW1["SharingWire"]
        SEL -- legacy --> KM1["kameo messaging"]
        SW1 --> R1["InboundRouter"]
        KM1 --> LW["LegacyWire"] --> R1
        KM1 --> KD["kameo dispatch (no store)"]
    end
    subgraph after
        OUT2["outbound ask"] --> SW2["SharingWire"] --> R2["InboundRouter"]
    end
```

## Goals / Non-Goals

**Goals:**

- One inbound path, one registry of remotely reachable messages, one outbound ask.
- No `Option` around the router and the policy store, and no protocol argument in access checks.
- Python provider sharing keeps working with one argument on a trusted network.

**Non-Goals:**

- Removing kameo. It keeps actor discovery (register and lookup on the DHT) and `RemoteActorRef` as the reference type.
- Removing `Owner::Local` and its branches in `provider_host_actor/streams.rs`. They serve streams opened inside the process, not legacy peers.
- A sequence number on every relayed message.

## Decisions

### D1. Every runtime has a policy; the file is optional

- `MeshStateStore` (`crates/querymt-remote/src/mesh_state.rs`) gains `in_memory()`: no path, not entered in the process-wide `OWNERS` map, and `save` does nothing. `MeshAccessStore::new` wraps it unchanged, so it supports policy-change subscriptions, access defaults and quotas.
- Bootstrap entry points in `mesh_runtime.rs`:
  - `bootstrap_mesh_runtime(config)` opens the mesh state file beside the identity (what `bootstrap_mesh_runtime_guarded` does today).
  - `bootstrap_mesh_runtime_with_policy(config, store)` stays for callers that bring a store, including `MeshAccessStore::new(MeshStateStore::in_memory())`.
  - `bootstrap_mesh_runtime_guarded` and the public `bootstrap_mesh_handle` are removed. `bootstrap_with_ingress` loses its `ingress` override and its `use_mesh_state_policy` flag; it becomes the private `bootstrap_with_store(config, store, state_owner: Option<_>)`. `bootstrap_mesh_runtime` passes the opened state file as `state_owner`, which makes it the handle's membership store and runs startup quota reconciliation, as the flag did (DEV-3).
- `MeshHandle::policy` becomes non-optional. `inbound_router()` returns `&Arc<InboundRouter>` and `quota_store()` returns `&Arc<dyn QuotaStore>`. `sharing_enabled` and `known_sharing` are removed.
- `MeshHandle::sharing_egress` exists to keep a handler registered on the router from holding the router. Today it returns a `MeshHandle` clone with `policy = None`, which a non-optional policy cannot express. `MeshHandle` is therefore split in two:
  - `MeshEgress` holds every current field except `policy`, and every method that does not read it: outbound asks (`sharing_call`), actor registration and lookup, peer identity, routes, scopes and peer events.
  - `MeshHandle { egress: MeshEgress, policy: MeshPolicy }` implements `Deref<Target = MeshEgress>` and keeps `inbound_router`, `quota_store` and `same_export_runtime`. `sharing_egress()` returns a clone of the first part.
  - The one ask in `request_timeout.rs` takes `&MeshEgress`; callers holding a `MeshHandle` pass it unchanged.
- A narrower type with only asks and peer identity does not work: `SessionActor::install_event_subscription` calls `lookup_actor` on the egress to resolve a relay by name.
- Holders of the egress change type: `PeerSubscription::egress` (`agent/remote/event_forwarder.rs`, used for the ask in `deliver` and the lookup in `agent/session_actor.rs`), `GuardedStreamStart` (`provider_host_actor.rs`) and `Relay::mesh` (`provider_host_actor/streams.rs`).

*Alternative: keep the mode without policy and only delete the legacy wire.* Rejected: the duplicate registry exists to serve that mode. *Alternative: a temporary file for the Python default.* Rejected: it writes state nobody asked for and needs cleanup.

### D2. The legacy wire and protocol selection are removed

- Removed from `mesh_ingress.rs` and `mesh_ingress/`: `Legacy`, `LegacyWire`, `MeshIngress::handle_legacy`, `InboundRouter::ask` for legacy requests, `legacy_denied`, `is_legacy_access_denial`. The swarm behaviour in `mesh_runtime.rs` drops its `ingress: LegacyWire` field.
- `InboundDelivery` is removed. Every route is an ask over the sharing protocol, so `InboundRouter::register` loses the parameter. Callbacks that were `LegacyTellV1Ask` (session relay, provider stream relay) are plain routes.
- `request_timeout.rs` keeps one ask (today's `ask_sharing_v1_with_timeouts`, renamed `ask`) and `RemoteAskFailure`. `ask_remote_with_timeout`, `ask_with_sharing`, `ask_with_sharing_timeouts` and `with_sharing_protocol` are removed. Their callers move to the one ask: `mesh_client.rs` (four `with_sharing_protocol` sites and the catalogue read), `agent-runtime` `model_inventory.rs`, `model_registry.rs`, `agent/remote/remote_call.rs`, `agent/remote/admission.rs`, `agent/handle/ext_mesh.rs`, and `delegation/root.rs`, which today asks `GetNodeInfo` over kameo directly.
- A peer that does not support the sharing protocol fails the libp2p protocol negotiation. That already classifies as `SharingCallError::UnsupportedProtocol`, then `ProtocolMismatch`, which `reject-stale-mesh-references` reports as the incompatible-build error.
- `SharingRequest::Probe` stays. `agent/handle/ext_mesh.rs` `incoming` uses it to tell an incompatible peer from an unreachable one. `MeshHandle::sharing_protocol` becomes a boolean probe.
- Code used only by the legacy branches goes with them: the size preflight and legacy oversize remapping of `provider_transport.rs` (a request over the 50 MiB limit fails in the sharing codec as a transport error, DEV-4) and the `ProviderChatRequest` host route, reachable only on the legacy wire; chat uses `MeteredChat` (DEV-6).

### D3. Access checks lose the protocol argument

`SharingProtocol` (`peer_access.rs`) is removed, with the parameter on `InboundAccess::permits`, the `PeerGrant::allows_*` methods, `PeerRequest::protocol`, `guarded_read`, quota reservations and `Owner::Peer`. Each legacy branch is deleted, not replaced:

- `router.rs` `InboundAccess::permits`: the "legacy needs Full" rule goes.
- `provider_share/guarded.rs`: the legacy check in `authorize` goes.
- `agent/remote/node_manager.rs`: `active_sessions` is omitted when sessions are not shared; the numeric placeholder for old decoders goes.
- `agent/handle/ext_mesh.rs`: `MeshPeerIncomingAccess::Legacy` and its branch in `incoming` go. Typeshare output is regenerated.
- `agent-core` `ScheduleOrigin::Peer` loses `protocol`, and `SchedulePeerProtocol` is removed. A due peer schedule is already authorised against the current grant: the `ScheduledPrompt` handler builds its authority with `TurnAuthority::from_stored_origin`, which reads the grant from the store, and calls `TurnAuthority::check`, which refuses a grant that does not permit sessions and emits `ScheduledExecutionFailed`. Only the protocol argument of that check goes. The enum is serialised into `schedules.config_json` with `#[serde(tag = "kind")]` and without `deny_unknown_fields`, so a stored `protocol` key is ignored on read. No migration is needed.

### D4. One registry of remotely reachable messages

`remote_msg_impl!` and the equivalent macros for the node manager, relay, provider host and stream router shrink to the trait implementations that give each message its wire id (`impl RemoteMessage<M> for A`). The `linkme` entries for `REMOTE_MESSAGES` and `REMOTE_ACTORS` are removed, with the `_internal` imports. kameo's inbound dispatch is never enabled, so nothing reads them. With no declaration registry, the route coverage test `guarded_routes_cover_every_declared_wire_message` becomes `guarded_routes_match_the_pinned_access_table`: it pins the access of every routed message but cannot check that every `RemoteMessage` impl has a route (DEV-2).

`session_registry.rs` drops `link_remote`, `unlink_remote`, the `linked` flag on prepared and installed attachments, and the link-death source of `RemoteSessionDisconnect`. Verification on next use from `reject-stale-mesh-references` is the only liveness mechanism.

`CachedMeshTransport` drops its discovery prewarm, which asked a peer's `RegistryExchangeActor` for `GetRegistrations` over the removed kameo wire. The `registry_exchange` module (`RegistryExchangeActor`, `GetRegistrations`, `NotifyRegistration`, `RegistrationEntry`) is removed with it; the lookup cache fills on a miss and is evicted on peer expiry as before (DEV-9).

*Alternative: keep the registrations as dead entries.* Rejected: they are the larger half of the duplication this change removes.

### D5. Python binding

`PyMeshRuntime::lan` in `crates/py/querymt-py/src/lib.rs`:

- With `peer_access_store`, it opens the file as today.
- Without it, it uses `MeshAccessStore::new(MeshStateStore::in_memory())`.
- Both go through `bootstrap_mesh_runtime_with_policy`. The check "`lan_access` requires `peer_access_store`" is removed.
- The default of `lan_access` stays `"none"`, the same default as the agent's `[mesh] lan_access`.

`examples/share_provider.py` passes `lan_access="full"` and says what that means. `examples/remote_chat.py` needs no argument: a client needs no grants of its own to use what a host shares. The README section "LAN Provider Sharing" is rewritten: the paragraph about a client without a store using the legacy protocol is removed.

*Alternative: default `lan_access` to `"full"` when no store is given, to keep today's behaviour.* Rejected: an argument that changes its default with another argument is hard to explain, and the permissive default is the behaviour this change removes. The cost is one keyword in a sharing script.

### D6. Tests and examples move to a runtime with policy

- `agent/remote/test_helpers.rs` `get_test_mesh` starts with an in-memory store and `lan_access = full`, so tests that do not concern access keep passing. Tests that assert grants keep their own bootstrap (`agent/remote/tests.rs`).
- `crates/querymt-remote/examples/share_openai.rs` uses an in-memory store and reads the LAN default from `QMT_LAN_ACCESS` (`none` or `full`, default `none`).
- `crates/agent/examples/qmtcode.rs` already calls the agent's wrapper in `crates/agent/src/mesh_access.rs`; the wrapper calls the renamed entry point.
- In-process fixtures that simulate several nodes deliver to the node's own actors through its own inbound router: under `cfg(test)` or the `querymt-remote` `test-support` feature (enabled only by dev-dependencies), `MeshEgress::sharing_exchange` hands a request addressed to the node's own peer id to its router (DEV-8). Tests that streamed through `Owner::Local` to an in-process router now run the guarded path (`Owner::Peer`) and assert its frames (DEV-7).
- The session and relay route seams of `SessionActor::on_start` and `EventRelayActor::on_start`, and `session_actor::seed_loopback_peer_run`, compile under `cfg(test)` or the `querymt-agent-runtime` `test-support` feature (enabled only by `querymt-agent` dev-dependencies). `querymt-agent` fixtures that reach a host session's pending interactions or cancel it as a remote member seed a turn of the loopback peer first, since the guarded routes give a peer only its own run (DEV-10).

## Risks / Trade-offs

- [A node on an older build can no longer use or serve anything] → Intended. The failure is the incompatible-build error, and the access report shows `incompatible`.
- [A Python script that shared a provider with default arguments now shares nothing, silently for the host] → README, example and CHANGELOG state it. `share_provider` logs a warning, and issues it as a Python `UserWarning` (a Python process has no `log` backend), when the runtime has no saved grant and `lan_access` is `"none"`.
- [About 20 runtime test modules change their mesh] → The helper defaults to full LAN access, so behaviour under test is the same. The first full `cargo t-runtime` after the helper change shows any test that relied on the absence of a router.
- [Removing kameo registrations could break something that reads them] → Checked in kameo 0.22.2: the slices are read only by inbound message, link and unlink handling in `remote/messaging.rs`. The mesh integration tests in `querymt-remote` and `querymt-agent-runtime` confirm discovery and asks still work.
- [`add-mesh-peer-access` specifies legacy interoperability and is partly implemented] → Its superseded requirements and tasks are removed in the same apply (tasks.md group 6). Code written for its legacy tasks is deleted here.
- [`querymt-gpui` shows a "Legacy sharing" state] → Removed in this change, with its tests.

## Migration Plan

1. Apply `reject-stale-mesh-references`.
2. Apply this change and upgrade every mesh node together. A saved `mesh_state.json` is read unchanged. Stored schedules are read unchanged.
3. Python users who share a provider add `lan_access="full"` or a `peer_access_store` with grants.
4. Rollback is the previous build on every node. No persisted format changes.
