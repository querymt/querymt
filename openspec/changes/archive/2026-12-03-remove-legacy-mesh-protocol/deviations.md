# Deviations

## DEV-1: Kameo's message registry is still read by tests that deliver to a local actor through a plain kameo swarm
- Ref: tasks 4.1 (design D4, "kameo's inbound dispatch is never enabled, so nothing reads them")
- Planned: remove every `linkme` entry for `REMOTE_MESSAGES` and `REMOTE_ACTORS`; nothing reads them.
- Implemented: the entries are removed (querymt-remote: `provider_catalog.rs`, `provider_host_actor.rs`, `provider_host_support.rs`, `provider_stream_router.rs`; agent-runtime: `remote_actor_impl.rs`, `node_manager.rs`, `registry_exchange.rs`). Eight querymt-remote tests that sent to an actor of the same process through a plain `kameo::remote::Behaviour` (`init_local_actor_swarm`, `mesh_fixture`) now fail, because kameo's own inbound dispatch needs the registry: `provider_host_actor::streams::tests::{host_numbers_stream_messages_contiguously_from_zero, live_stream_reports_progress_and_honors_scoped_controls, upstream_error_flushes_pending_data_before_the_typed_terminal, host_setup_failure_reaches_consumer_as_sequenced_provider_error, expired_lease_interrupts_a_silent_upstream}` (these stream through `Owner::Local` to a `RemoteActorRef` of an in-process router via `tell`), and `mesh_client::tests::{mesh_chat_uses_the_targets_scope_and_forwards_generation_options, catalog_discovery_prefers_the_best_matching_route_without_a_node_manager, provider_chat_only_retries_transport_failure_before_dispatch}` (they relied on the legacy local ask path). They are left failing and unfixed.
- Why: design D4's risk check missed tests that use kameo's inbound path for in-process delivery. The next coder must decide: rewrite those tests to deliver through the router/`SwarmCommand::Sharing` path, or give the test fixtures a test-only registration. A `#[cfg(test)]` registration would still contradict the `rg 'distributed_slice|_internal::'` check of 4.1.
- Contradicts a requirement or design decision: no (a test-coverage question, not a behaviour requirement), but 4.3 and the group checks cannot pass until it is settled
- Status: resolved. The first option was taken (see DEV-7 and DEV-8): the eight tests now deliver through `MeshHandle`, the sharing protocol and the node's own inbound router; no registration was reintroduced, `#[cfg(test)]` or otherwise. `querymt-remote`: 320 passed.
- Ruling: resolved (reviewer). Confirmed: `rg 'distributed_slice|_internal::' crates/agent-runtime/src crates/querymt-remote/src` has no match, and `cargo nextest run -p querymt-remote --all-features` passes (326 after review fixes). Note: the same migration is still missing for the `querymt-agent` runtime tests (see the review verdict), which are outside this entry's eight tests.

## DEV-2: Route coverage test no longer enumerates declared messages
- Ref: tasks 4.1; `agent/remote/tests.rs` `guarded_routes_cover_every_declared_wire_message`
- Planned: not specified (the test read `_internal::REMOTE_MESSAGES`).
- Implemented: renamed `guarded_routes_match_the_pinned_access_table`. It still pins the access of every routed message of the node manager and session actor, but no longer checks that every declared `RemoteMessage` impl has a route, because the declaration registry is gone.
- Why: no registry exists to enumerate the declared messages.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. No spec requirement covers the enumeration; design D4 removes the registry it read. Design D4 now records the renamed test and its narrower check.

## DEV-3: `bootstrap_with_ingress` replaced by `bootstrap_with_store` with an optional state owner
- Ref: task 1.2, design D1
- Planned: `bootstrap_with_ingress` loses its `ingress` override and `use_mesh_state_policy` flag.
- Implemented: both are gone; the private function is now `bootstrap_with_store(config, store, state_owner: Option<_>)`. `bootstrap_mesh_runtime` passes the opened mesh state file as `state_owner`, which makes it the handle's membership store and triggers startup quota reconciliation, as `use_mesh_state_policy` did.
- Why: the LAN-only handle kept the state file as its membership store before; keeping that and the reconciliation needs one bit of information.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Private function; behaviour of `bootstrap_mesh_runtime` matches the removed `bootstrap_mesh_runtime_guarded` (checked against the baseline). Design D1 updated.

## DEV-4: Size preflight and legacy oversize remapping deleted with the legacy branches
- Ref: task 2.3, `provider_transport.rs`
- Planned: not specified.
- Implemented: `ensure_mesh_request_fits`, `remote_ask_request_size`, `remote_tell_request_size`, `remap_legacy_oversize_eof` and their tests were used only on the legacy branches of `mesh_client.rs`; they are deleted. Requests over the 50 MiB limit now fail in the sharing codec as a transport error, without the preflight message.
- Why: dead code after the legacy branches went (clippy -D warnings).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. No spec requirement covers the preflight message; the 50 MiB codec limit still applies. Design D2 updated.

## DEV-5: Router test for reply suppression kept as a sharing-protocol test
- Ref: task 2.2 (delete `legacy_router_suppresses_reply_after_grant_changes`)
- Planned: delete the test.
- Implemented: converted to `router_suppresses_reply_after_grant_changes`, which drives `handle_v1` and expects `SharingRejection::Changed` (the other two listed tests are deleted).
- Why: the behaviour it checks (revoke and restore during a handler) still applies to the sharing path for a non-handler route.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Keeping coverage of reply suppression on the remaining path contradicts nothing. Task 2.2 updated.

## DEV-6: Legacy provider chat route removed
- Ref: task 2.2 / design D3
- Planned: not named.
- Implemented: the `ProviderChatRequest` host route (`LegacyAsk`, Full access) is removed from `provider_share/guarded.rs`. The `RemoteMessage<ProviderChatRequest>` impl stays; chat uses `MeteredChat`.
- Why: it was reachable only on the legacy wire.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Confirmed `KameoMeshClientTransport::send_chat_request` sends `MeteredChat`; no client sends a bare `ProviderChatRequest`. Design D2 updated.

## DEV-7: The eight DEV-1 tests exercise the guarded path, so some assertions changed
- Ref: DEV-1; `provider_host_actor/streams.rs` tests, `mesh_client.rs` tests
- Planned: move the tests onto the sharing protocol (DEV-1, first option).
- Implemented: `streams.rs` `Fixture` is a node that hosts and receives the stream itself (`MeshHandle::new_loopback_for_test`, `ProviderShare::install_guarded`, `register_peer_relay`); requests and controls go through `request_timeout::ask`, so the stream runs as `Owner::Peer`. The guarded path differs from `Owner::Local` in observable frames, so the tests assert those: data and the `Done` terminal arrive as `ChunkBatch`, lease expiry and cancellation arrive as `ProviderError` (kinds `Timeout` and `ConnectionClosed`), a duplicate start is refused with `mesh_quota_duplicate_attempt`, the request id is a UUID, and the setup failure of `host_setup_failure_reaches_consumer_as_sequenced_provider_error` is a failing `chat_stream` of the provider (a missing provider is now refused synchronously). `mesh_client::tests::provider_chat_only_retries_transport_failure_before_dispatch` is renamed `provider_chat_failure_is_never_retried_or_resent`: with no probe before the dispatch there is no pre-dispatch failure, so both failures must be non-retryable and each is one outbound request. The `Owner::Local` relay itself is no longer covered end to end in `querymt-remote` (only by `client_restarts_mid_stream`).
- Why: the guarded path is the only one a peer can reach; `Owner::Local` relays to a `RemoteActorRef` need kameo's message registry.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Checked that no production caller starts an `Owner::Local` stream: `KameoMeshClientTransport::send_stream_request` uses `request_timeout::ask`, which reaches the guarded route (`Owner::Peer`); only a local `ActorRef` send (tests) reaches the `Owner::Local` handler. Design D6 updated.
- Ruling addendum (whole-change review): "no pre-dispatch failure" holds for every failure but a failed dial (`OutboundFailure::DialFailure`), which sends nothing. `mesh_client::sharing_error` now reports it as a retryable `ConnectionRefused` transport error and admission as `BeforeDispatch`, as the shared `RemoteAskFailure` mapping already did (tests `only_a_failed_dial_is_a_retryable_provider_failure`, `failed_dial_to_the_inviter_lets_admission_try_another_peer`). A timeout or a closed connection stays non-retryable. Status unchanged: accepted.

## DEV-8: Loopback delivery in `MeshEgress` behind a `test-support` feature
- Ref: DEV-1, design D1 (`MeshEgress`)
- Planned: not specified.
- Implemented: `querymt-remote` has a `test-support` feature (and `cfg(test)`) under which `MeshEgress::sharing_exchange` delivers a request addressed to the node's own peer id to its own `InboundRouter`. `agent-runtime` enables the feature in its dev-dependencies. `MeshHandle::new_loopback_for_test`/`grant_full_to_self` and `ProviderShare::install_guarded` (extracted from `register_scope`) support the fixtures.
- Why: a node cannot dial itself, and the in-process fixtures simulate several nodes.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The feature is enabled only from dev-dependencies (`querymt-agent-runtime` `[dev-dependencies]` and its own `test-support`, which only `querymt-agent` dev-dependencies enable), so release builds have no loopback; `cargo hakari verify` passes. Design D6 updated.

## DEV-9: `RegistryExchangeActor` and the cache prewarm removed
- Ref: review verdict (`CachedMeshTransport::prewarm_cache_for_peer`), task 4.1; `crates/agent-runtime/src/agent/remote/{cached_transport,registry_exchange,mod}.rs`
- Planned: not named; the reviewer asked to remove or migrate the prewarm, which sent `GetRegistrations` as a raw kameo ask (the removed wire format).
- Implemented: removed. `prewarm_cache_for_peer`, its `PeerEvent::Discovered` trigger, the `local_registrations` table, the spawn and DHT registration of `RegistryExchangeActor`, and the whole `registry_exchange` module (`GetRegistrations`, `NotifyRegistration`, `RegistrationEntry`, `RegistryExchangeActor`, with their `mod.rs` exports) are deleted. `CachedMeshTransport` keeps its lookup cache (filled on a miss from the Kademlia lookup) and the eviction on `PeerEvent::Expired`.
- Why: the actor existed only to serve the prewarm; migrating it would add a new guarded route and access class for a latency optimisation. Nothing else read it (`rg` over `crates`, docs).
- Contradicts a requirement or design decision: no. Public API of `querymt-agent-runtime` shrinks: list it in the CHANGELOG "removed API" entry of task 6.1.
- Status: accepted
- Ruling: accepted (reviewer). The prewarm sent `GetRegistrations` as a raw kameo ask, the wire this change removes, and kameo's inbound dispatch is never enabled, so against an upgraded peer it could only fail; removing it loses no working behaviour. No spec requirement covers the prewarm or the actor; no reference remains in `crates` or `docs`. Design D4 records the removal; task 6.1 now names the removed `querymt-agent-runtime` API for the CHANGELOG.

## DEV-10: querymt-agent fixtures seed a loopback peer run where the sharing protocol scopes interactions and cancels to the peer's own run
- Ref: review verdict (39 `querymt-agent` failures); `runtime_tests/remote_session_actor_ref.rs`, `runtime_tests/handle/core_a.rs`
- Planned: move the fixtures onto the sharing-protocol loopback without weakening assertions.
- Implemented: besides attaching the test mesh to `RemoteSession`, setting the host config's mesh, routing node managers (`test_helpers::fixtures::route_node_manager`) and widening the session and relay route seams (`SessionActor::on_start`, `EventRelayActor::on_start`) from `cfg(test)` to `cfg(any(test, feature = "test-support"))`, six tests (pending elicitation and permission listing/claiming/resolving, remote cancel) now seed a turn of the loopback peer on the host session with the new `session_actor::seed_loopback_peer_run` (test-support, `#[doc(hidden)]`) and register their interactions under that run id (previously `run_id: None` or `"run"`). `test_remote_ref_subscribe_unsubscribe_roundtrip` passes the relay's real sequence id and session id (the host binds a subscription to the relay it resolves). `owner_finishes_and_persists_prompt_after_observer_dies` no longer links the relay (`link_remote` is removed); the relay is killed as before. The cancel test also bounds its event loop at 5 s (it spun on sync-completed events when no Cancelled arrived). `register_session_routes` stays `pub(crate)`: the on_start seam registers the routes, so it needs no export.
- Why: over the sharing protocol a peer reaches the pending interactions and cancels only of a run it started; the old kameo path acted with owner authority. The assertions of the tests are unchanged.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted (reviewer). No new peer behaviour: `PeerInteractionScope`, `lock_peer_interactions` and the guarded interaction/cancel routes are unchanged from baseline `7642700fd`, so a sharing-protocol peer was already limited to its own run; only the removed legacy kameo dispatch (owner authority) is gone, which is the intended removal. Release builds cannot contain the seams: `test-support` of `querymt-agent-runtime` is enabled only by `querymt-agent` `[dev-dependencies]` (resolver 2), `cargo tree --workspace -e features,normal -i querymt-agent-runtime` shows no `test-support`, and `cargo hakari verify` passes. The test changes only seed the run and pass real relay ids; assertions are unchanged (checked in the diff). Design D6 records the seams.


## DEV-11: Incompatible-peer access report is tested through the probe seam, not a real non-sharing peer
- Ref: task 3.4, `mesh-sharing-protocol / Peer on an incompatible build in the access report`; `agent/handle/ext_mesh.rs`
- Planned: test `peer_on_an_incompatible_build_in_the_access_report` calls `querymt/mesh/getPeerAccess` for a connected peer that does not support the sharing protocol.
- Implemented: `incoming` is split into `incoming` and `incoming_after_probe(agent, mesh, peer, probe)`, where `probe` is the future of `MeshHandle::sharing_protocol`. The test feeds the answer `Ok(false)` (what `sharing_protocol` returns for `UnsupportedProtocol`, covered in `mesh_handle.rs` tests) and asserts the report serialises as `{"status":"incompatible"}`; it also asserts that a failed probe reports `unavailable`. `unreachable_peer_in_the_access_report` runs end to end through `handle_ext_method("querymt/mesh/getPeerAccess")`. Typeshare: `MeshPeerIncomingAccess` in `ext_mesh.rs` is not a typeshare type; the generated output goes to the untracked `target/generated/types.ts`, so the committed change is the hand-written union in `scripts/generate-types.sh` (the `"legacy"` member removed). `scripts/generate-types.sh` was run (typeshare 1.13.4) and its output has no `legacy` status.
- Why: every `querymt-remote` node speaks the sharing protocol, so a real peer without it cannot be started in `querymt-agent-runtime` tests; `querymt-remote` has no public constructor with an intercepted swarm.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted (reviewer). Contradicts no requirement or design decision: design D2 says `incoming` uses the probe to tell an incompatible peer from an unreachable one, and production behaviour is unchanged (`incoming` passes the real `MeshHandle::sharing_protocol` future to `incoming_after_probe`). The scenario is covered by composition: `mesh_handle.rs` tests assert `sharing_protocol` answers `false` for a peer whose protocol negotiation fails (`UnsupportedProtocol`) and `true` otherwise, and `peer_on_an_incompatible_build_in_the_access_report` asserts `Ok(false)` reports `incompatible` and a failed probe `unavailable`. No tracked generated file needs regeneration: `scripts/generate-types.sh` writes to the untracked `target/generated/types.ts`, and no tracked `.ts`/binding file names a `legacy` status. Design D3 and task 3.4 stand as written.

## DEV-12: Python share tests run the host in a child process
- Ref: task 5.2, `python_share_with_default_arguments`, `python_share_on_a_trusted_network`, `python_share_with_a_policy_file`; `crates/py/querymt-py/src/lib.rs` `mod tests::mesh_fixture`
- Planned: each test starts two runtimes through the function from 5.1 on loopback.
- Implemented: the client runtime starts in the test process and the host runtime in a child process: the test re-executes its own binary (`std::env::current_exe()`, `--exact tests::mesh_fixture_host`, configured by `QMT_PY_TEST_HOST_*` environment variables; the test body returns at once when the variables are unset). Both go through `lan_runtime_config` and `start_lan_runtime`; the host shares a stub provider through `share_models` (the function `share_provider` uses), and counts the chats it serves in a file the parent reads. `querymt-py` gained `[dev-dependencies]` `async-trait`, `tempfile` and `uuid`.
- Why: a mesh runtime is one per process (`bootstrap_mesh_runtime_with_policy` of a second runtime in the same process fails with `libp2p swarm error: swarm already bootstrapped`, kameo's `ActorSwarm` singleton), so two runtimes cannot share a test process.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted (reviewer). Contradicts no requirement (`mesh-sharing-protocol / Python share ...` scenarios are each covered end to end over loopback TCP between two nodes) and no design decision: both runtimes start through `lan_runtime_config` and `start_lan_runtime`, the functions `PyMeshRuntime::lan` uses (design D5). One mesh runtime per process is a kameo constraint (`ActorSwarm` singleton). The tests, like the rest of the workspace's mesh tests, rely on nextest's process per test (`.config/nextest.toml`; the task commands use nextest). The dev-dependencies are test-only. Task 5.2 records the child process.

## DEV-13: Task 7.3 (two-agent and Python share/refuse check against a real provider) not run (later run; closed)
- Ref: task 7.3
- Planned: start two agents on this build and confirm session attach, a remote provider stream and `querymt/mesh/getPeerAccess` in both directions; then run `examples/share_provider.py` with and without `lan_access="full"` against `examples/remote_chat.py` and confirm the second is refused with an access error.
- Implemented: not run, task left unticked. Instead: `maturin develop` builds the module and `help(querymt.MeshRuntime.lan)` shows the new docstring (task 5.4); the Python cases are covered by `python_share_with_default_arguments` (refused with an access error, no upstream call), `python_share_on_a_trusted_network` (`lan_access="full"`, served) and `python_share_with_a_policy_file`, with a host process and a client process on loopback and a stub provider (DEV-12); `getPeerAccess` in both directions, session attach and the provider stream are covered by the `querymt-agent` runtime tests (`cargo t-agent`, 596 passed) and the `querymt-agent-runtime` mesh tests (`cargo t-runtime`, 3225 passed).
- Why: the examples build the `openai` provider through `Registry.default()`, which refreshes the user's provider cache in `~/.qmt` and pulls OCI plugins, and the allowed case spends real OpenAI credits; `lan_access="full"` plus mDNS would also expose that key to every peer on the user's network while the check runs. Two agents on isolated state need a deterministic provider and a free port pair, which this environment does not provide without touching `~/.qmt`.
- Contradicts a requirement or design decision: no
- Status: closed — task 7.3 run and ticked on 2026-12-03 (observations under task 7.3). Previously: deferred — user runs 7.3 manually after merge (user decision, 2026-12-03). Before that: open — awaiting the user's two-agent run (decision: user runs 7.3)
- Decision (user): option (b). The user runs the two-agent check and the Python share/refuse pair on an isolated HOME with a deterministic provider, following the runbook under task 7.3. Task 7.3 stays unticked until the user reports the results; it now expects the refused Python case to report the provider "not found on mesh" instead of an access error. The reviewer's Python-half observations stay recorded under 7.3. The whole-change review checks that this entry is closed.
- Decision (user, 2026-12-03, replaces "keep 7.3 unticked until the user reports before merging"): merge the change now. The user runs the manual two-agent check and the Python share/refuse pair (task 7.3, runbook unchanged) after everything else is in place. Nothing else in the change depends on that check. Task 7.3 stays unticked and pending; this entry does not block the merge, and the whole-change review does not require it closed. The user closes it, and ticks 7.3, when reporting the results.
- Ruling: open (reviewer). Not a contradiction of a spec requirement or design decision, but the two-agent check is the plan's only cross-process check of real agents, and dropping it is a scope decision for the user. The reviewer ran the Python half safely (task 7.3 records it): the share/allow case passes the access check, the default case issues the new warning and hides the provider. One finding for the user: as written, 7.3 expects the refused case to show an access error, but through the Python API the client gets "not found on mesh" because the host filters its catalog by grant (from `add-mesh-peer-access`). The request-level access error is covered by `python_share_with_default_arguments`. Options: (a) accept the existing coverage (`cargo t-agent` in-process loopback nodes, the two-process Python tests, the reviewer's Python run) and tick 7.3 with the recorded observations; (b) run the two-agent check yourself on an isolated HOME with a deterministic provider; (c) keep 7.3 open for a later coder with a provider fixture.
- Ruling: deferred (reviewer, 2026-12-03), applying the user's decision. This is not a contradiction of any spec requirement or design decision, and no other task depends on 7.3. 7.3 stays unticked with its runbook. This entry does not block the merge. It stays pending until the user reports the run, then ticks 7.3 and sets this entry to resolved.
