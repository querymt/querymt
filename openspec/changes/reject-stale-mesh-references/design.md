# Design

## Context

See proposal.md for the incident and motivation. The facts that shape the design:

- A remote reference is `(peer id, sequence number)`. kameo's counter is a private static that restarts at 0 per process (`kameo-0.22.2/src/actor/id.rs` `ACTOR_COUNTER`), and a node keeps its peer id across restarts. A reference held by a peer therefore survives a restart and may resolve to another actor.
- On a mesh with access policy, kameo links are refused (`crates/agent-runtime/src/agent/session_registry.rs`, the `link_remote` block that tolerates `BadActorType`). The holder of a reference gets no signal when the actor dies. It learns only from the failure of its next request.
- The ingress (`crates/querymt-remote/src/mesh_ingress/router.rs` `InboundRouter::dispatch`) answers `ActorNotRunning` only when the actor id is unknown. When the id is known but has no route for `(actor kind, message)`, it answers `UnknownMessage`.
- `UnknownMessage` classifies as `ProtocolMismatch` (`crates/querymt-remote/src/transport_failure.rs` `classify_remote_send_error`), which three places read differently:
  - `RemoteTransportFailure::is_retryable_kind` excludes it, so neither recovery engine replaces the attachment;
  - `crates/agent-runtime/src/agent/event_chunk.rs` `chunk_with_fallback` reads it as "owner lacks chunked transfer", falls back to paging and records that in `CHUNK_SUPPORT` for the process;
  - `crates/agent-runtime/src/agent/remote/actor_ref.rs` `require_interaction_support` reads it as "node must be upgraded".
- Two engines replace a failed attachment and retry once: `LocalAgentHandle::call_through_remote_attachment` (`handle/remote_connect.rs`, used by loads) and `LocalAgentHandle::execute_session_operation` (`handle/session_operation.rs`, used by operations). They use different predicates and different rules for a fresh attachment.
- The provider host relay (`crates/querymt-remote/src/provider_host_actor/streams.rs` `send`) turns every send error into a `String`; `deliver_front` then treats each one as a temporary disconnect and retries until the reconnect grace expires.
- The agent only ever starts a mesh with access policy (`crates/agent/src/mesh_access.rs`, `crates/agent-runtime/src/api/mesh/runtime.rs`, `crates/agent-runtime/src/agent/remote/mesh/join.rs`). Test helpers and provider-only embeddings also use a mesh without policy, where kameo's own inbound dispatch delivers session messages directly.

```mermaid
flowchart TD
    REQ["request: actor id, actor kind, message"] --> I{"actor id exported?"}
    I -- no --> ANR["ActorNotRunning"]
    I -- yes --> K{"exported actor is of this kind?"}
    K -- "no (new)" --> ANR
    K -- yes --> S{"session route: session id matches?"}
    S -- "no (new)" --> ANR
    S -- "yes / not a session route" --> M{"route for this message?"}
    M -- no --> UM["UnknownMessage = incompatible build"]
    M -- yes --> RUN["authorise, run handler"]
    ANR --> REC["holder: replace attachment once, repeat"]
    UM --> ERR["holder: incompatible-build error, no retry"]
```

## Goals / Non-Goals

**Goals:**

- A stale reference always fails as "actor not running, not delivered", whichever actor now holds the id.
- One recovery engine for every request that goes through a session attachment.
- One meaning for a protocol mismatch.
- No memory of a peer's capabilities derived from a failed request.

**Non-Goals:**

- Unique actor ids across restarts (needs kameo to allow seeding its counter).
- Enforcing the session id on a mesh without access policy. That mode is removed in `remove-legacy-mesh-protocol`.
- Ending a relay on a handler error returned by the receiving node (for example a refused sender). Only failures that prove the receiver is gone end the relay early.
- Proactive reattachment after an owner returns.

## Decisions

### D1. The ingress records the actor kind per exported actor

`Routes` in `mesh_ingress/router.rs` changes from `HashMap<ActorId, HashMap<(actor, message), Arc<Route>>>` to `HashMap<ActorId, ActorRoutes>`, where `ActorRoutes { actor: &'static str, messages: HashMap<&'static str, Arc<Route>> }`. `InboundRouter::dispatch` compares the request's actor kind with `ActorRoutes::actor` and takes the existing "not exported" branch on a mismatch (debug log, `ActorNotRunning`). The warning and `UnknownMessage` remain for a matching kind with an unknown message or a delivery the route does not accept. `register_checked`, `registered_messages` and the `is_current` re-check after authorisation follow the new shape.

*Alternative: keep the map and scan the inner keys for another actor kind.* Rejected: it encodes "one kind per id" as a search instead of as the data structure.

### D2. Session requests are wrapped with their session id, checked in the route

A wire wrapper `ForSession<M> { session_id: String, message: M }` (new, in `crates/agent-runtime/src/agent/messages.rs`) is the payload of every session request sent over the sharing protocol. The message id on the wire stays that of `M`, through one blanket implementation:

```rust
impl<M> RemoteMessage<ForSession<M>> for SessionActor
where SessionActor: RemoteMessage<M>
{ const REMOTE_ID: &'static str = <SessionActor as RemoteMessage<M>>::REMOTE_ID; }
```

`InboundRouter::register` and `ask_sharing_v1_with_timeouts` are both generic over `A: RemoteMessage<M>` and take the id and the payload type from that one parameter, so `querymt-remote` needs no change for this decision. The implementation was checked for coherence against the concrete per-message implementations with a stand-alone compile.

- Owner: `register_session_routes` in `agent/remote/remote_actor_impl.rs` gains the session id. The session route helpers (`route`, `route_direct`, `route_read` as used for `SessionActor`) decode `ForSession<M>` and compare `session_id` before `ask_local`. A mismatch returns the failure `ask_local` already builds for a stopped actor: `ActorUnavailable`, `NotDelivered`. It travels as the route's typed error, as that failure does today, and the holder reads it through `AgentError::transport_failure()`, so it is handled the same as the ingress's `ActorNotRunning`. All four wire error types of session routes implement `RemoteCallError::transport`. The holder decodes a handler error as the route's wire error type (not the reply's own error type), so a message whose reply cannot fail, such as `GetMode`, still surfaces the typed refusal (DEV-7).
- Session routes accept only the sharing protocol (`InboundDelivery::V1Ask` instead of today's `InboundDelivery::Ask`). A legacy-format request has no wrapper; accepting it would need a second decoder and would skip the check.
- Holder: `SessionActorRef::Remote { actor_ref, peer_label, remote_node_id, mesh }` becomes `SessionActorRef::Remote(RemoteSession)` with the same fields plus `session_id`. One method `RemoteSession::ask(message, timeouts)` replaces the 21 `ask_remote` call sites in `actor_ref.rs`; no other code asks a remote session actor. It takes the message by value, because the wrapper owns it and the ask requires a `'static` payload.
- `RemoteSession::ask` selects the protocol with the existing `with_sharing_protocol`: the sharing branch sends `ForSession<M>` through `ask_sharing_v1_with_timeouts`, the legacy branch (a mesh without policy, or a bare reference in tests) sends `M` through kameo as `ask_remote` does today. The timeout naming and logging of `ask_remote` move with it.
- The public constructor `SessionActorRef::remote(actor_ref, peer_label)` gains a `session_id` argument.

*Alternative: add `session_id` to each message struct.* Rejected: about 30 structs, and a new message can forget it. *Alternative: check inside each `SessionActor` handler.* Rejected: the handler would run, and the check would be repeated per handler. *Alternative: carry the id in the request envelope.* Rejected: the envelope is kameo's `SwarmRequest`.

Relay callbacks (`register_session_relay`) and provider stream relays (`provider_stream_router.rs` `register_peer_relay`) already check the sender and the session or request id, so they need only D1.

### D3. One recovery engine

`call_through_remote_attachment` and the retry half of `execute_session_operation` merge into one function in `handle/session_operation.rs`:

```
with_remote_attachment(session_id, operation, replay: ReplayRule, windowed, initial, call) -> Result<(T, ResolvedSession), SessionOperationError>
```

`call` takes an owned `ResolvedSession`, which carries the `ConnectedRemoteSession` (outcome, bookmark) the load's sync step needs. `initial` is the attachment a caller has just obtained from the connect coordinator, so that the engine does not resolve it again (which would report it as `Reused` and repeat its history request); without it the engine resolves through `session_ref_for_operation`. `windowed` is passed to the replacement's backfill. Loads and reads use the new idempotent `SessionOperation::Read`. `execute_session_operation` remains as a thin wrapper over the engine for operations (DEV-5).

- It resolves the attachment through `session_ref_for_operation`, runs `call`, and on a transport failure for which `is_retryable_kind()` holds, calls `replace_failed_remote_attachment` once and repeats `call` if `replay` allows it.
- `ReplayRule::Always` is used by loads and reads. Operations pass the existing `SessionOperation::can_retry_after_recovery` decision.
- The rule "a fresh attachment is never replaced" disappears. The bound is one replacement per call.
- Today there are three ways to obtain an attachment for a request. Operations read the registry directly in `session_ref_for_operation` and connect only when nothing is installed. Loads go through the connect coordinator (`connect_remote_session_gated`, outcome `Reused`). `remote_session_config_options` (`handle/core.rs`) reads the registry directly and has no recovery; it is called from the load and from `handle/send_agent_config.rs`. After this change all three use `session_ref_for_operation`, and `remote_session_config_options` runs through the engine with `ReplayRule::Always`.
- `load_remote_snapshot` (`handle/model_registry.rs`) runs only its sync step through the engine, then builds the snapshot. This keeps today's order: replace a stale attachment before considering the stale local copy. `RemoteSnapshotError::DeadAttachment`, `RemoteAttachmentCallError`, `ConnectedRemoteSession::reused_attachment_failed` and `attachment_unreachable` are removed.

*Alternative: keep both engines and align their predicates.* Rejected: the two already drifted once, and D4 needs one resolve point.

### D4. Unverified attachments, checked at the resolve point

- The registry entry of an installed attachment (`session_registry.rs` `RemoteRelayRegistration`, which already holds `relay_actor_id` and `relay_dht_name`) gains `unverified: bool`, reported in `RemoteAttachmentSnapshot`.
- A watcher subscribed to `MeshHandle::subscribe_peer_events` sets it for every attachment whose owner is the peer of `MeshEvent::Expired`. That event is sent by `handle_connection_closed` (`crates/querymt-remote/src/mesh_events.rs`) when the last connection to a peer closes. It is started once per mesh in the way `ensure_remote_node_cache_invalidation_task` (`handle/remote_nodes.rs`) is. A lagged receiver marks all remote attachments unverified.
- New session message `VerifyAttachment { relay_actor_id, relay_dht_name }` with reply `AttachmentStatus { subscribed: bool }`, served under the Sessions grant. The owner answers from `SessionActor::relay_forwarder_handles`: true when it holds a forwarder for the sender's relay under that name and `EventForwarderHandle::is_finished()` is false. Both checks are needed: a forwarder that ended (grant lost, relay gone, or a handler error from the relay) stays in the map until it is replaced or unsubscribed. A forwarder does not end on a timeout or a closed connection, so an owner that kept running answers true after an outage. The key is built from the authenticated sender, as in `UnsubscribePeerEvents`.
- Verification lives in the reuse branch of `connect_remote_session_gated`, which every load and client attach already passes and which holds the per-session connect gate, so concurrent uses verify once. `session_ref_for_operation` keeps its direct registry read for a verified attachment and calls `ensure_remote_session_connected` for an unverified one. That makes the coordinator the only place that sends `VerifyAttachment`. `subscribed: true` clears the flag. `subscribed: false`, or "actor not running", replaces the attachment. Any other failure leaves the flag set and is returned.

```mermaid
sequenceDiagram
    participant C as client
    participant A as attaching agent
    participant O as owner
    Note over A,O: connection lost, attachment marked unverified
    C->>A: session/load
    A->>O: VerifyAttachment (for session S)
    alt owner restarted, id unknown or reused
        O-->>A: actor not running
        A->>O: resolve S again, subscribe, attach
    else owner kept running, delivery ended
        O-->>A: subscribed = false
        A->>O: resolve S again, subscribe, attach
    else owner kept running, delivery alive
        O-->>A: subscribed = true
    end
    A->>O: history chunk after local tip
    O-->>A: newer events
    A-->>C: load response
```

*Alternative chosen against by the user: drop attachments when the connection is lost.* A short network interruption would then discard every attachment and its relay.

### D5. A protocol mismatch maps to one error, in one place

`RemoteSession::ask` maps a transport failure of kind `ProtocolMismatch` to `AgentError::RemoteNodeUpgradeRequired { node }` (existing variant in `crates/agent-runtime/src/error.rs`). That error carries no transport failure, so the engine does not retry it. `require_interaction_support`, `is_unsupported_message` and their call sites are removed.

### D6. Chunked transfer is the only history message between nodes

- Removed from the mesh: the routes and `remote_msg_impl!` registrations for `GetEventStream` and `GetEventStreamSince` in `remote_actor_impl.rs`. Both stay as local actor messages.
- `SessionActorRef::check_history_access` sends a chunk request with `after = i64::MAX` and a one-event limit.
- `recover_source_gap` (`agent/remote/event_backfill.rs`) pages with chunk requests.
- The remote arm of `SessionActorRef::get_event_stream` collects chunks. `get_event_stream_since` loses its remote arm and is removed from `SessionActorRef`; `collect_event_stream_pages` goes with it.
- Removed from `event_chunk.rs`: `ChunkSupportCache`, `CHUNK_SUPPORT`, `chunk_with_fallback`, `chunk_from_pages`. Removed from `actor_ref.rs`: `owner_supports_chunks` and the `GetHistory` fallback in `get_user_prompts`. Removed from `event_backfill.rs`: `replace_local_copy` and its branch in `RemoteSync::open`.

### D7. One history authorisation per reused load

Both branches of `RemoteSync::open` send at least one chunk request (`request_apply` directly, or through `forward_until_tip`). `sync_remote_for_load` (`handle/remote_connect.rs`) captures `RemoteSyncState::denial_generation` before `open`, then records the result the way `authorize_remote_history` does: success calls `note_history_authorization`, `MeshAccessDenied` calls `note_history_denial`. The trailing `authorize_remote_history` call for a reused attachment is removed.

### D8. The relay keeps the kind of a send failure

`streams.rs` `send` returns `Result<(), RelaySendError>` with `Gone(String)` and `Transient(String)`. `Gone` is `ActorNotRunning`, `ActorStopped`, `UnknownActor`, `UnknownMessage` or `BadActorType`. This is the set `destination_is_gone` in `agent/remote/event_forwarder.rs` already uses; the predicate moves to `querymt-remote` and both use it. `deliver_front` takes its existing grace-expired exit on `Gone`.

### D9. Stream receivers are released when their session stops

`crates/querymt-remote/src/mesh_client.rs` `STREAM_ROUTER_CACHE` maps `(local peer, host, session id)` to a `ProviderStreamRouterActor`, registers its relay route and never removes either. The session id in the key is the one `SessionProvider` (`crates/agent-runtime/src/session/provider.rs`) writes into the provider params as `_remote_session_id`: a session's `SessionHandle` passes its public id, `ProviderRequest::new` defaults to `"standalone"`, and `chat_stream` uses `"unknown-session"` when the param is absent.

- New public function in `querymt-remote` (`kameo-mesh`), in `mesh_client.rs`: `async fn release_session_stream_receivers(mesh: &MeshHandle, session_id: &str)`. Under the cache's write lock it removes every entry keyed by this mesh's peer id and this session id, for every host. For each it calls `InboundRouter::withdraw_actor` when the mesh has a router, then stops the actor, in that order. Holding the write lock means `get_or_create_stream_router` cannot hand out a receiver that is being withdrawn.
- `SessionActor::on_stop` (`crates/agent-runtime/src/agent/session_actor.rs`) calls it under `cfg(feature = "remote")`, after `self.run.cancel()`. It uses `self.config.provider.mesh_handle()`, the handle `SessionProvider` builds `MeshChatProvider` with, and falls back to `self.mesh`. kameo runs `on_stop` for every stop reason, including kill and panic (`kameo-0.22.2/src/actor/spawn.rs`), so close, delete, stop and unload need no call of their own.
- A stream still in progress ends from both sides. Cancelling the run drops the stream, whose `CancelOnDrop` (`remote_chat_provider.rs`) sends the host a cancel. The host's next relay to the withdrawn receiver is refused as "actor not running" and ends through D8.
- Receivers keyed `"standalone"` or `"unknown-session"` are never released. There is at most one of each per provider host.
- No timer and no per-receiver activity state are added.

```mermaid
sequenceDiagram
    participant S as SessionActor
    participant C as stream receiver cache
    participant R as InboundRouter
    participant H as provider host
    Note over S: actor stops (close, delete, stop, unload, kill)
    S->>S: on_stop: cancel run
    S->>C: release_session_stream_receivers(mesh, session id)
    C->>R: withdraw_actor(receiver)
    C->>C: remove entries, stop receivers
    H->>R: relay message to old receiver
    R-->>H: actor not running
    Note over H: relay ends (D8)
```

*Alternative: retire receivers by idle time (a 300 s lifetime and a sweeper task).* Rejected: it adds a timer, activity state on every receiver and paused-time tests, and it withdraws receivers of sessions that are still running. *Alternative: a hook registry in `querymt-remote` that the runtime subscribes to.* Rejected: there is one caller, so a direct function is enough. *Alternative: release when the provider object is dropped.* Rejected: one receiver serves every provider object of a session and host, so it would need reference counting.

### D10. Span scope in the remote chat provider

`crates/querymt-remote/src/remote_chat_provider.rs` `chat_stream` holds `setup_span.enter()` across awaits, so other tasks polled on that thread log inside the span. The setup future is wrapped with `.instrument(setup_span.clone())` and the guard removed.

## Risks / Trade-offs

- [All nodes must run this build; a mixed mesh fails session requests] → The failure is the explicit incompatible-build error from D5. CHANGELOG and `docs/docs/agent/mesh.md` say so.
- [A session that nobody uses after its owner restarts shows no live events until its next use] → Accepted with the "verify on next use" choice. Any load, operation or subscription repairs it. Recorded as a non-goal in the proposal.
- [The engine may now replace an attachment that was installed a moment ago] → One replacement per call bounds it. A second failure is returned.
- [A mesh without access policy has no session id check] → Only test helpers and provider-only embeddings use it, and `remove-legacy-mesh-protocol` removes it. D1 does not apply there either, since that mode does not use the ingress router.
- [`add-mesh-peer-access` is in flight and specifies the paged fallback and legacy session access] → Its `remote-session-sync` delta, task 2.4 and the session part of task 1.5 are updated in the same apply (tasks 2.6 and 4.6).
- [A receiver is withdrawn while a host still holds its reference] → The host's next relay gets "actor not running" and ends through D8. A new stream gets a new receiver.
- [A provider call that starts after the session stopped, or that uses a session's id while the session is not loaded, creates a receiver that is not released until that session next stops] → At most one per session and host. The run is cancelled before the release, and task 5.4 asserts that no receiver is left after a stop.
- [`VerifyAttachment` adds one request to the first use after a connection loss] → One request per attachment per outage, single-flight under the connect gate.

## Migration Plan

1. Upgrade every mesh node to a build with this change, and restart them. No persisted state changes.
2. Rollback is the previous build on every node. Local copies of remote history written by either build are readable by the other.

## Open Questions

- Should a handler error from the receiving node, such as "stream request not registered", also end a relay early? It does not change the specs or tasks here; it can be decided when that path is traced.
