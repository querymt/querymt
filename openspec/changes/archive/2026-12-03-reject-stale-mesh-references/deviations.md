# Deviations

## DEV-1: Legacy-protocol relay revocation test removed
- Ref: task 2.4 (session routes accept `InboundDelivery::V1Ask` only), `agent/remote/tests.rs` `revocation_stops_session_relay_without_stopping_local_observers`
- Planned: tasks do not mention this test.
- Implemented: removed the test. It subscribed a relay through `handle_legacy` and observed delivery by `tell` on the legacy protocol, which session routes no longer serve. Revocation of a V1 subscription stays covered by `v1_subscription_survives_quota_edits_but_not_revocation`. The part "a local observer keeps receiving after the peer's revocation" is no longer asserted by a test.
- Why: the test's setup (legacy subscription, legacy `tell` delivery) cannot exist after 2.4; a V1 rewrite needs a LAN transport dialling itself, which the V1 test's comments say the fixture cannot do.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: the reviewer restored the lost assertion in `v1_subscription_survives_quota_edits_but_not_revocation`: a local fanout observer subscribed before the peer's subscription is counted in the retirement baseline and must receive the durable event written after the revocation. The legacy test stays removed; its setup cannot exist after 2.4.

## DEV-2: Owner on an incompatible build / later request tested at the translation level
- Ref: task 2.5, tests `owner_on_an_incompatible_build`, `later_request_to_the_same_node` in `agent/remote/actor_ref_tests.rs`
- Planned: tests through a request to an owner that answers "unknown message".
- Implemented: the failure translation of `RemoteSession::ask` is the free function `translate_failure` in `actor_ref.rs`; the two tests feed it an "unknown message" failure (from `RemoteSendError::UnknownMessage` and from `SharingCallError::UnsupportedProtocol`) and check the incompatible-build error, that it carries no transport failure (so no engine retries), and that a later failure to the same node translates as for any node (nothing is remembered). They do not send a request over a mesh.
- Why: a mesh with access policy cannot send a sharing-protocol request to a peer in the same process (`DialFailure`: the LAN transport does not dial itself), and the fixtures need one process-local peer id. A two-node in-process mesh was not available as a test fixture.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: no requirement fixes how the scenarios are exercised. The owner-side refusals are covered over the ingress in `agent/remote/tests.rs`; the holder-side mapping is the single function `translate_failure` that every `RemoteSession::ask` goes through. "No other history request is sent in its place" holds because the mapped error carries no transport failure, so `is_unsupported_message` never matches it; group 4 removes the fallback code. tasks.md 2.5 updated.

## DEV-3: "Run of session B is not cancelled" asserted through the actor's idle state
- Ref: task 2.3, `reference_reused_by_another_session`
- Planned: assert that the run of session B is not cancelled.
- Implemented: the test sends the cancel for session A to the actor of session B, asserts the typed `ActorUnavailable`/`NotDelivered` refusal (which is returned before `ask_local`) and that session B is idle and unchanged. The mode change scenario asserts the mode of session B is unchanged. No run is started in session B.
- Why: starting a run needs a provider fixture; the refusal happens before the actor is asked, which the typed failure and `mode_change_aimed_at_another_session` show.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the refusal is returned before `ask_local`, so the actor receives no message; the typed refusal plus the unchanged state of session B prove the scenario. tasks.md 2.3 updated.

## DEV-4: Task 5.1 started before groups 3 and 4
- Ref: instructions (work through the groups in order), task 5.1
- Planned: groups 3 and 4 before 5.
- Implemented: 5.1's code was done before 3 and 4 because group 3 needs a two-node fixture that does not exist (see DEV-2), and my budget ended in the middle of the planning of group 3. No code of group 3 or 4 was changed. 5.1 is left unticked: `destination_is_gone` moved to `querymt-remote` (exported), `RelaySendError { Gone, Transient }`, `deliver_front` ends on `Gone` and `run` sends nothing afterwards (`Delivery::receiver_gone`), and `relay_expires_grace_when_the_receiver_stays_disconnected` became `client_restarts_mid_stream`, but that test does not assert the provider-request cancellation, and the transient-failure tests of 5.2 (`client_briefly_unreachable`, `client_unreachable_for_the_whole_grace`) do not exist: the unguarded `Owner::Local` fixture has no way to make the receiver time out (an unguarded `send_ack` has no timeout), so the grace-expiry path through transient errors lost its only test.
- Why: budget, and the missing fixture.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the order of groups is an instruction, not a spec or design decision, and no code of groups 3 and 4 was touched. The partial 5.1 code keeps the timeout path unchanged (D8), but grace expiry on timeouts has no test until 5.2 adds `client_unreachable_for_the_whole_grace`; tasks.md 5.1 and 5.2 record what is left and the missing fixture.

## DEV-5: Engine shape of `with_remote_attachment`
- Ref: task 3.1, design D3
- Planned: `with_remote_attachment(session_id, replay: ReplayRule, call)` returning `(T, ResolvedSession)`, resolving through `session_ref_for_operation`.
- Implemented: `with_remote_attachment(session_id, operation, replay, windowed, initial, call)`. `call` takes an owned `ResolvedSession` and returns any future (a borrowing `BoxFuture` could not capture the caller's references). `initial: Option<ConnectedRemoteSession>` lets a load that has just connected an attachment run through the engine without resolving it again, which would report a fresh attachment as `Reused` and send an extra history request. `ResolvedSession` carries the `ConnectedRemoteSession` (outcome, bookmark) that `sync_remote_for_load` needs. A new `SessionOperation::Read` (idempotent) names loads and reads. `ReplayRule::Always` also returns plain `Failed`/`Connect` errors, `PerOperation` keeps the `OutcomeUnknown` rules. `execute_session_operation` stays as a thin wrapper over the engine for its seven callers. `windowed` is passed on to the replacement's backfill.
- Why: the callers' futures borrow local state; the load path needs the bookmark and outcome; the fresh-attachment rule is gone but the first call after a connect must not repeat the connect's own history request.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D3's decisions hold: one engine, one replacement per call, replay by `ReplayRule`, resolution through `session_ref_for_operation` unless the caller has just connected the attachment through the coordinator (which is where verification lives, D4). The wider signature, `ResolvedSession.connected` and `SessionOperation::Read` are interface detail. design.md D3 updated with the built signature.

## DEV-6: Group 3 tests run on the unguarded test mesh; guarded holder path covered by a loopback seam
- Ref: tasks 3.2 and 3.5 (tests on a mesh with access policy), `session_load_after_the_owner_restarted` for an id that now belongs to another kind
- Planned: `session_load_after_the_owner_restarted` and the other `handle/remote_connect.rs` tests on a mesh with access policy.
- Implemented: the tests (`session_load_after_the_owner_restarted`, `mode_change_after_the_owner_restarted`, `session_no_longer_exists_on_the_owner`, `owner_restarted_while_a_session_was_attached`, `connection_lost_while_the_owner_kept_running`, `owner_stopped_delivering_events_during_the_outage`, `attachment_not_used_after_the_outage`, `verify_attachment_reports_live_and_ended_delivery`) use the shared test mesh (kameo dispatch, no ingress router). Two guarded meshes cannot run in one process (one process-local peer id; a guarded mesh does not dial itself). Instead a `#[cfg(test)]` seam `RemoteSession::loopback_v1` hands a request to the session actor of the same guarded mesh to its ingress as the sharing protocol would, and `holder_request_to_a_stopped_session_actor_is_not_delivered` (`agent/remote/tests.rs`) asserts the typed `ActorUnavailable`/`NotDelivered` failure through it. The case "the old id now belongs to an actor of another kind" is covered at the ingress by `reference_reused_by_an_actor_of_another_kind` (group 1), not at the load level. `attachment_not_used_after_the_outage` drives `watch_attachments` with its own broadcast channel, because a test in this crate cannot raise `MeshEvent::Expired` on a real mesh. "Exactly one verification request" in `connection_lost_while_the_owner_kept_running` is asserted as: attachment kept, flag cleared, no event transferred again; verification requests are not counted.
- Why: no two-node in-process fixture exists (DEV-2); the shared test mesh has no ingress router.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: no requirement fixes the mesh a test runs on. The spec scenarios are exercised: the load and mode change after a restart go through a new attachment, the holder's guarded request to a stopped actor yields the typed refusal the engine replaces on (loopback seam, `#[cfg(test)]` only, private, with a `None` stub in other builds), and the other-kind refusal is asserted at the ingress. For "Connection lost while the owner kept running" the reviewer tightened the test to assert one history request and no event transferred; that no second verification follows is shown by the cleared flag, since only the coordinator sends `VerifyAttachment` and only for a flagged attachment. The reviewer also fixed a race the review found: a verification answered before a later connection loss cleared that loss's mark (now guarded by an outage count, test `verification_older_than_the_last_outage_keeps_the_mark`). tasks.md 3.2 and 3.5 updated.

## DEV-7: Holder decodes a session route's wire error type
- Ref: design D2 ("the holder reads it through `AgentError::transport_failure()`"), `RemoteSession::ask`
- Planned: not mentioned.
- Implemented: `RemoteSession::ask` decodes a handler error as the route's wire error type (`WireError::Wire`, `WireOf<M>`) instead of the reply's own error type, and converts the legacy kameo error with `From`. Before, a message whose reply cannot fail (`Infallible`, e.g. `GetMode`) failed to decode the owner's typed "actor not running" refusal ("unknown variant `RemoteTransport`") and surfaced as a non-retryable `Serialization` failure, so no recovery happened. Found by `holder_request_to_a_stopped_session_actor_is_not_delivered`.
- Why: without it the typed refusal of D1/D2 does not reach the recovery engine for those messages.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: needed for D2's own decision that the holder reads the refusal through `AgentError::transport_failure()`; without it infallible replies lose the typed refusal. design.md D2 updated.

## DEV-8: Group 4 tests live in `agent/remote/tests.rs` and `session_actor.rs`
- Ref: tasks 4.1, 4.4, 4.5
- Planned: `gap_in_the_live_relay` in `agent/remote/event_backfill.rs` tests; `reopening_while_attached_asks_the_owner_once` and `owner_denies_history_on_a_reused_attachment` counted through `load_telemetry` in the load tests; the unchanged scenarios of 4.5 each with a test of its name.
- Implemented: `event_backfill.rs` has no test module and a guarded owner is needed, so `gap_in_the_live_relay`, `reopening_while_attached_asks_the_owner_once`, `reopening_while_still_attached`, `owner_denies_history_on_a_reused_attachment` and `paged_history_request_from_another_node` are in `agent/remote/tests.rs` (`node_manager_tests`) on a `ReusedAttachment` fixture: a guarded owner mesh whose session actor is reached through the `RemoteSession::loopback_v1` seam (DEV-6) and a viewer handle calling `sync_remote_for_load` with a `Reused` `ConnectedRemoteSession`. The one-request count uses `LoadProbe`. The sync scenarios of 4.5 were renamed in `session_actor.rs`: `typical_remote_session_transfers_in_one_request_without_live_updates` became `first_open_of_a_remote_session` (4,000 events instead of 3,000), `on_demand_and_fill_transfer_each_event_once` became `overlapping_fetches`, `undone_turns_disappear_after_epoch_resync` became `undo_on_the_owner`, and `reopen_transfers_only_new_events` was split into `reopening_without_new_activity` and `reopening_after_new_activity`. The load response of `reopening_while_still_attached` is asserted as the events held in the viewer's journal after the sync barrier, not as a rendered snapshot.
- Why: no test module in `event_backfill.rs`; the denial scenario needs an owner that can withdraw a grant, which only a guarded mesh provides.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: test location only; each named scenario has a test of its name that exercises it (one request counted through `LoadProbe`, denial on a guarded owner that withdraws the grant, journal contents after the sync barrier, which is what the load response is built from). tasks.md 4.1, 4.4 and 4.5 updated.

## DEV-9: Group 5 relay tests live in `provider_share/guarded/tests.rs`; `session_stops_mid_stream` simulates the client's refusal
- Ref: tasks 5.2, 5.3
- Planned: `client_briefly_unreachable` and `client_unreachable_for_the_whole_grace` in `provider_host_actor/streams.rs` tests (the latter written anew with a receiver that times out); `session_stops_mid_stream` in `provider_share/guarded/tests.rs` asserting the host's behaviour after the session stops.
- Implemented: the guarded `StreamFixture` in `provider_share/guarded/tests.rs` already scripts the receiver's replies (ack, disconnect, silence), so the two timeout tests are existing tests of that file, renamed: `guarded_stream_reconnect_retries_data_and_terminal_without_restarting_inference` became `client_briefly_unreachable` and `guarded_stream_grace_expiration_settles_before_delivering_scoped_timeout` became `client_unreachable_for_the_whole_grace`. No new test was written for them; the `streams.rs` fixture (`Owner::Local`) still cannot make a receiver time out. `session_stops_mid_stream` answers the host's relay with "actor not running" through the scripted ingress reply, as the node does once `release_session_stream_receivers` has withdrawn the receiver, and asserts that the relay ends within the grace, the attempt is settled (the provider request is cancelled) and no further relay command is sent. The release itself is asserted in `mesh_client.rs` tests (the router answers `ActorNotRunning` for a released receiver) and in `stopping_a_session_releases_its_stream_receivers`; no single test crosses both, since the host fixture's receiver is scripted and not a real node. The `mesh_client.rs` tests build a guarded mesh by setting `MeshHandle::policy` on a fixture mesh with a `MeshAccessStore`. `client_restarts_mid_stream` asserts the cancellation by running the relay with a stream whose sender reports closure.
- Why: the renamed tests already cover the scenarios; the fixture of the planned location cannot produce a transient failure.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the scripted ingress reply is the refusal a released receiver produces, which `session_stops_after_its_streams_ended` asserts on a real router, so the two halves of "Session stops mid-stream" are both covered. The reviewer changed `client_briefly_unreachable` so its first relay fails with a timeout (`OutboundFailure::Timeout`), as the scenario states, instead of a closed connection; `client_unreachable_for_the_whole_grace` leaves the attempt unanswered until the grace expires. tasks.md 5.2 and 5.3 updated.

## DEV-10: Two-node check (c) deferred
- Ref: task 6.3 (c)
- Planned: send a cancel through an attachment made before the owner's restart and confirm no other session's run is cancelled.
- Implemented: (a) and (b) were run on two machines (results in tasks.md, group 6). (c) was not run.
- Why: deferred by the maintainer. Setting it up needs the restarted owner to give the old actor id to another session: S1 attached from A and idle when B is killed (an in-flight prompt makes A drop the attachment), S1 not opened on either node after the restart, S2 opened first on B so it takes the old id (the restarted B was seen to hand out the same id, 6, in the same order), a run in S2, then a request for S1 from A. An idle S1 offers no cancel in the UI, so the check needs either a raw `session/cancel` or a mode change on S1 (scenario `Mode change aimed at another session`). Because A marks the attachment unverified on the disconnect, `VerifyAttachment` is refused and the attachment replaced before the request is sent, so the run would show the verification guarding S2 rather than the `ForSession` check on the request itself.
- Contradicts a requirement or design decision: no
- Status: deferred
- Ruling: covered in-process by `reference_reused_by_another_session`, `mode_change_aimed_at_another_session` (owner-side `ForSession` refusal on a guarded mesh) and `owner_restarted_while_a_session_was_attached` (verification and replacement on next use). The two-node run of (c) remains open.
