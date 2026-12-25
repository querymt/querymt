# Deviations archive

## DEV-1: "Artifact progress is still recorded" has no production emitter to test
- Ref: specs/session-journal-content/spec.md, scenario "Artifact progress is still recorded"; task 7.2
- Planned: a tool records an artifact as progress and the journal contains a `progress_recorded` event for it.
- Implemented: the only production emitters of `progress_recorded` were the two sites 7.2 removes; `ToolContext::record_progress` stores nothing. `artifact_progress_is_still_recorded` (`tool_calls.rs`) pins what is left: `RuntimeContext::record_progress(Artifact, ..)` stores an entry and its `ProgressRecorded` event is journaled.
- Why: the scenario described a path that did not exist before this change.
- Decision: user
- Decided by: user (2026-12-23), option (a): "The scenario describes what exists: an artifact entry stored through the session runtime, with its event emitted, is stored and journaled. The current test checks this. No code change."
- Applied: scenario rewritten to the arbiter's wording. No code change.
- Status: accepted

## DEV-2: Per-run context-window announcement stored `provider_changed` on every run
- Ref: specs/session-journal-content/spec.md "The model selection is recorded only when it changes"; `announce_reported_window` (`session_actor.rs`); main spec `model-context-window` "A run announces the window its provider reports"
- Planned: every stored `provider_changed` follows the "only when it changes" rule.
- Implemented (first round): the announcement was unchanged; the main spec required it on every run.
- Why: the two specs conflicted for this site.
- Decision: user
- Decided by: user (2026-12-23), option (b): "Announce only when the reported window differs from the last recorded one. Fewer events, but changes a main-spec scenario, the code and existing test assertions now."
- Applied: `announce_reported_window` flushes the writer, reads `last_provider_changed` and skips the emit when provider, model, `config_id`, node, `context_limit` and `model_id` all match; a differing or missing event, or a failed read (logged), emits. Specs (`session-journal-content`, new `model-context-window` delta), design D14, proposal, `event-ordering.md`, CHANGELOG and tests updated. Rewind follow-up: DEV-6.
- Status: resolved

## DEV-3: New default method `EventJournal::last_provider_changed`
- Ref: task 7.4; design D14 ("the task picks the cheapest source for most recent")
- Planned: the whole-session state a load already computes is the first candidate; no public signature changes.
- Implemented: `EventJournal::last_provider_changed(session_id)` (`crates/agent-core/src/session/event_journal.rs`), default scanning the stream; the SQLite override reads one row through the partial index `idx_event_journal_provider_changed` (no schema change).
- Why: finalizing a session runs apart from the load snapshot, and a tail read cannot be bounded. The method is additive with a default.
- Decision: user
- Decided by: user (2026-12-23), option (a): "Keep the method. SQLite reads one row through an existing index."
- Applied: none (also used by `announce_reported_window`, see DEV-2).
- Status: accepted

## DEV-4: The load path records the provider node of the configuration
- Ref: task 7.4; spec "provider node" in the compared fields
- Planned: not stated; the load path wrote `provider_node_id: None`.
- Implemented: `finalize_session_with_index` uses the control state's `provider_node_id` when its effective model binds the same configuration id, for the comparison and the stored event; otherwise `None`.
- Why: comparing against `None` would differ on every load of a session on another node.
- Decision: arbiter
- Decided by: arbiter. RULING DEV-4: "(a) The spec compares the provider node, and the model-switch event already stores the binding's real node (`session_actor.rs:1341`). If a load recorded `None` instead, every load of a session on another node would store a new event, which breaks \"Loading ... SHALL NOT store one\". The shape of the event doesn't change, only the node value it carries now matches the binding; the code is at `session_materializer.rs:1502-1512` and stays as it is."
- Applied: none (code unchanged).
- Status: accepted

## DEV-5: A load no longer refreshes the context limit from the catalog
- Ref: task 7.4; spec "The model selection is recorded only when it changes"; `docs/docs/agent/event-ordering.md`
- Planned: a loading client still learns the current model and context limit.
- Implemented: the load comparison uses provider, model, configuration and node; the client's limit is that of the most recent `provider_changed`, so a changed catalog limit shows only after a switch or a run's announcement. A reported window is no longer replaced by the catalog value on load.
- Why: comparing `context_limit` on load would store events the spec forbids.
- Decision: arbiter
- Decided by: arbiter. RULING DEV-5: "(a) The spec's compared fields are provider, model, configuration and provider node. Adding `context_limit` would store events the requirement forbids, which would need a spec change. `acp-session-updates` (line 420) only asks for the current model's context limit in the load summary, without naming the catalog as its source. `event-ordering.md:43` already documents the new behaviour, and a provider-reported window (for example from llama.cpp) is no longer overwritten on load. The code stays as it is."
- Applied: none (code unchanged).
- Status: accepted

## DEV-6: A connected client can keep a pruned limit after a rewind
- Ref: `announce_reported_window` (`session_actor.rs`); `cleanup_revert_on_prompt` (`undo.rs`); spec delta `model-context-window` "Repeated announcement stores nothing"
- Planned: a connected client shows the reported window when no repeat is sent (DEV-2, user option (b)).
- Implemented: a new prompt after an undo deletes journal rows from the frontier prompt up to the run's start (`delete_session_events_range`), `provider_changed` included, before the run's announcement. Example: run 1 announces 24,576; after prompt 2 the user switches away and back (event with catalog limit 131,072); undo to prompt 2; new prompt. The prune deletes both switch events, the last surviving event records 24,576, so the run announces nothing. A connected client saw 131,072 live and keeps it until it reloads (a load shows 24,576). Before DEV-2, the run's announcement repaired it.
- Why: the comparison sees only the surviving rows; nothing tells live clients that the pruned selection is gone.
- Decision: arbiter
- Decided by: arbiter (option (b)). RULING DEV-6: "(b) Option (a) does not work as written. `emit_ephemeral` (`session_event_stream.rs:420-471`) does skip `classify_durability` on the owner, but the mesh forwarder turns the event back into an `AgentEvent` (`event_forwarder.rs:198`), and the relay classifies it again by kind (`event_relay.rs:311`), so a peer would store it as a durable `provider_changed` with no idempotency key. The narrower variant (the run after a prune announces even when the surviving event matches) would store or send an event that breaks \"The same reported window stores nothing\" and \"Repeated announcement stores nothing\", so it needs a spec change. Option (b) fixes the sequence inside the existing specs with no kernel lines. Undo never reverts the model selection (`undo.rs` does not touch the control state), so switch rows still describe the selection in force. After the prune the last row is (Y, 131072), and the run's announcement at `session_actor.rs:4007` then stores (Y, 24576) under \"A different reported window is recorded\". Replay does not repeat the model-changed notice (`shared.rs:3180-3185`), and no existing test asserts that these rows are pruned."
- Applied: `delete_session_events_range` (`agent-sqlite` `event_journal.rs`) exempts `PROVIDER_CHANGED_TAG` (`NOT IN (?4..?8)`, `llm_request_end` is `?9`); trait doc exempt list (`agent-core` `event_journal.rs`) and the rewind bullet of `docs/docs/agent/event-ordering.md` name it; CHANGELOG half sentence; tasks.md 7.4 note. Tests: `rewind_keeps_provider_changed` (`agent-sqlite`, `tests.rs`) and `run_after_a_rewind_announces_the_reported_window` (`agent-kernel`, `prompt_usage_tests.rs`); both failed before the change. No kernel production lines.
- Status: resolved (2026-12-23)
