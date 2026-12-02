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

## DEV-4: Manual check 6.3 run by hand, with a note on the 512-token wording
- Ref: tasks.md 6.3
- Planned: manual qmtcode check with a real cached GGUF model.
- Implemented: run on commit `d5556ca05` (clean tree) with `unsloth/Qwen3.5-9B-GGUF:Q5_K_M` (Metal, mmproj auto-discovered). Each scenario ran on its own isolated qmtcode (fresh config dir and sessions DB, loopback ACP WebSocket) with the new `libqmt_llama_cpp` dylib. The context meter was read as the `usage_update` `size` from a raw ACP client, because `qmacp` does not print it. 6.3 is ticked.
  - Neither `n_ctx` nor `fit`: the log says `Fitted model to device memory: n_gpu_layers=-1, n_ctx=262144`. `session/new` produced `provider_changed` with `context_limit: null` and no `usage_update`. After the first prompt `provider_changed(262144)` came before `llm_request_start` and `usage_update` had `size=262144`. After a second prompt the run announced 262,144 again, `size` stayed 262,144 and `used` rose from 572 to 599. A session reload replayed `size=262144`.
  - `n_ctx = 65536`: the fit still ran (`n_ctx=65536` in the log) and the meter showed `size=65536`.
  - `fit = false`, no `n_ctx`: the load logged `No context size is set for <model>: fit = false. The provider reports no context window … Set n_ctx to choose a size.` No `Fitted model` line, no `provider_changed` with a limit and no `usage_update`. The request completed.
  - Image prefill on a fitted model (default fit, 384x384 PNG): the request completed and the model described the image. The meter showed `size=262144`. The first request stopped at the test's `max_tokens = 64` while thinking, and output-limit recovery issued a second request that finished.
- Why: the check needs a real model and a GPU runtime, which were available for this run.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. All scenarios of 6.3 behaved as specified. One observation, not a deviation from any requirement: the warning text and the Risks row for a skipped or failed fit say that generation uses llama.cpp's 512-token default, and that most agent requests then fail. In the no-fit run, a 546-token prompt completed, because requests with tools go through the prefill path, which sizes the context to the prompt up to the trained size. Only the tool-less generation path leaves `n_ctx` unset and gets the 512 default. The wording is accurate for tool-less generation and overstated for agent sessions with tools. It is left as is for now; tightening it (the warning in `missing_context_size_warning`, the `n_ctx` row in `docs/docs/core/available-providers.md`, and the design Risks row) is a follow-up.

## DEV-5: The per-run announcement is skipped for a superseded binding (reviewer fix)
- Ref: design.md decision 5; tasks.md 4.1
- Planned: emit `provider_changed` after resolve whenever the provider reports a window. "Nothing is resolved, compared or remembered."
- Implemented: `announce_reported_window` (`crates/agent-runtime/src/agent/session_actor.rs`) reads the session control state and skips the event when its effective binding (`llm_config_id`, `provider_node_id`) is no longer the run's pinned binding. Test: `superseded_binding_is_not_announced`.
- Why: prompt runs are spawned tasks, so a `SetSessionModel` can commit and announce model B while run A is still loading its model. Announcing A afterwards made clients show A as the selected model (`SessionConfigProjection::observe`) and left projections attributing the session to A. The spec requires the event to name "the session's provider, model and configuration", and a superseded binding no longer is.
- Contradicts a requirement or design decision: no requirement. It refines the wording of decision 5: no window is compared, only the binding identity.
- Status: accepted
- Ruling: accepted. design.md decision 5 and tasks.md 4.1 now describe the check.
