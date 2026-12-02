# Deviations

## DEV-1: Remote window test goes through the contract wire, not a remote snapshot
- Ref: tasks.md 5.3 `remote_llama_cpp_window_reaches_the_client`
- Planned: a remote snapshot whose contract capabilities carry 24,576 resolves to a profile whose `context_window` returns 24,576.
- Implemented: the test (in `session/provider.rs`) takes a host snapshot of a provider reporting 24,576, serializes its `contract_info()` to JSON and back as `ProviderContractInfo`, builds a `ModelProfile` from the deserialized capabilities, and asserts `context_window` returns 24,576. It does not build a `MeshChatProvider` with a negotiated contract.
- Why: a `MeshChatProvider` cannot be built with a canned negotiated contract without a mesh; the client side only copies `provider.capabilities()` onto the profile, and the contract round trip is the part that carries the window.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The JSON round trip covers the part that carries the window, and the client side only copies the contract capabilities onto the profile. It contradicts no requirement or design decision. tasks.md 5.3 now describes the test as built.

## DEV-2: `clippy -p querymt-remote --all-targets --all-features -D warnings` fails on an untouched file
- Ref: tasks.md 5.5
- Planned: the clippy command passes.
- Implemented: it fails with one `clippy::redundant_field_names` error at `crates/querymt-remote/src/peer_access/defaults.rs:833` (`lan: lan`). I confirmed it fails the same way with my changes stashed. I did not change that file. Clippy reports no finding in the files this change touched. 5.5 is ticked on that basis.
- Why: the error predates this change and is unrelated.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: resolved. The `redundant_field_names` finding at `crates/querymt-remote/src/peer_access/defaults.rs:833` was already in the baseline (4a45777a6). The reviewer fixed it (`lan: lan` to `lan`), and the 5.5 clippy command now passes.

## DEV-3: Announcement test reads the usage meter from a replay of the journal
- Ref: tasks.md 4.1 `fitted_size_announced_after_the_model_loads`
- Planned: assert the event order and check the ACP `usage_update` size.
- Implemented: the test (in `agent/prompt_usage_tests.rs`) drives a real prompt through the session actor, asserts from the durable journal that `provider_changed` (24,576) precedes the first `llm_request_start`, and takes the `usage_update` size from `replay_agent_events_to_session_notifications` over those journal events (24,576), not from a live ACP translator subscription.
- Why: the fixture exposes the journal, not a live ACP stream; the replay uses the same projection state as live delivery.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The replay runs the same projection the live translator uses, and the event order is checked on the durable journal. It contradicts no requirement. tasks.md 4.1 now describes the test as built.

## DEV-4: Manual check 6.3 not run
- Ref: tasks.md 6.3
- Planned: manual qmtcode check with a real cached GGUF model.
- Implemented: not run; 6.3 stays unticked.
- Why: no real GGUF model and GPU runtime were available to this session.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. 6.3 is a manual check that needs real hardware. It stays unticked in tasks.md and remains for whoever has a cached GGUF model and a GPU runtime. Nothing in the reviewed work deviates from the plan.

## DEV-5: The per-run announcement is skipped for a superseded binding (reviewer fix)
- Ref: design.md decision 5; tasks.md 4.1
- Planned: emit `provider_changed` after resolve whenever the provider reports a window. "Nothing is resolved, compared or remembered."
- Implemented: `announce_reported_window` (`crates/agent-runtime/src/agent/session_actor.rs`) reads the session control state and skips the event when its effective binding (`llm_config_id`, `provider_node_id`) is no longer the run's pinned binding. Test: `superseded_binding_is_not_announced`.
- Why: prompt runs are spawned tasks, so a `SetSessionModel` can commit and announce model B while run A is still loading its model. Announcing A afterwards made clients show A as the selected model (`SessionConfigProjection::observe`) and left projections attributing the session to A. The spec requires the event to name "the session's provider, model and configuration", and a superseded binding no longer is.
- Contradicts a requirement or design decision: no requirement. It refines the wording of decision 5: no window is compared, only the binding identity.
- Status: accepted
- Ruling: accepted. design.md decision 5 and tasks.md 4.1 now describe the check.
