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
