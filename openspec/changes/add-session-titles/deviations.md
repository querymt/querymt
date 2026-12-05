# Deviations

## DEV-1: Keep full fallback text searchable
- Ref: task 1.1; design D3, effective title and FTS projection
- Planned: Apply effective-title precedence to the search index and keep the existing fallback truncation.
- Implemented: Index the full initial intent only while it is the effective title; truncate it for display and metadata reads. Hidden names, generated titles, and fallbacks are not indexed.
- Why: The design does not specify whether to truncate the indexed fallback. This preserves existing fallback search matches while ensuring results display the same title as list and load.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Accepted. Search, list and load still report the same (truncated) effective title; only the index keeps the full fallback text. design.md D3 now states that the index holds only the effective title, with the fallback untruncated.

## DEV-2: Use existing load-response metadata for title state
- Ref: task 1.2; design D3, snapshot and replay/load metadata
- Planned: Make persisted metadata authoritative for snapshot loads and replay without introducing a new update type.
- Implemented: Put the local effective title and activity time in load-response `_meta.title` and `_meta.updatedAt`; do not change the typed history snapshot. Replay replaces the folded journal metadata with the persisted state before translating the existing `session_info_update`.
- Why: The design does not name a snapshot wire field. `_meta.title` already carries title metadata on remote loads, and using the response metadata avoids changing the history snapshot contract.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Accepted, with a review fix. Replay forced a `session_info_update` on every local load, even when the journal had no metadata patch, which broke `acp::shared::tests::session_new_load_and_resume_advertise_slash_commands` and D3's "keep replay's existing metadata contract". `replay_agent_events_with_title_state` now uses persisted values only when the journal already has a metadata patch; the load response `_meta.title`/`_meta.updatedAt` carries the persisted title on every load. design.md D3 records both rules.

## DEV-3: Runtime regression was verified green only
- Ref: task 1.2; repository focused red/green test policy
- Planned: Reproduce the runtime regression with the new test before applying the fix, then rerun the test after the fix.
- Implemented: Verified the focused runtime test after the runtime changes; did not run it against the pre-change setter and replay path. Task 1.1 did have a red and green run.
- Why: The test was added with the runtime changes, and the remaining session budget went to package validation rather than rebuilding the pre-change runtime.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: Resolved by the reviewer. With the parent's runtime sources and the new test, `effective_title_patch_agrees_with_subsequent_reads` failed (`Elapsed` at `stdio.rs:2358`: the reset published null, not the fallback title); with this change it passes. Recorded in tasks.md 1.2.

## DEV-4: Verify provider independence at the owner boundary first
- Ref: task 2.1; session-titles / Configured provider and model are independent of chat
- Planned: Verify that an eligible turn with `automatic = false` does not dispatch, then that explicit regeneration uses the configured title provider and model without changing chat.
- Implemented: The task 2.1 test parses omitted, default and manual-only settings and checks the owner-local resolver and factory directly. It does not complete a real turn or invoke regeneration; cover the manual-only turn followed by regeneration once those paths exist.
- Why: Task 2.1 only introduces the configuration and provider selection seams. Automatic dispatch and explicit regeneration are implemented in later tasks.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Accepted. The owner-boundary test is the right scope for 2.1: it checks the parsed omitted/default/manual-only settings, that the resolver receives only the configured provider, that the factory gets no chat system prompt, temperature, effort or API key, that `remote` builds with mesh fallback enabled still do not fall back to the mesh, and that the chat config is unchanged. The end-to-end half of the scenario is now an explicit obligation of task 3.2 (the first point where both automatic dispatch from 2.3 and explicit regeneration exist): test `manual_only_title_service_regenerates_with_the_configured_pair`, which is in 3.2's Verify filter. The scenario is complete only when 3.2 is ticked, so no entry stays open.

## DEV-5: Fail closed if the provider cannot bound its output
- Ref: task 2.2; design D2, bounded output budget
- Planned: Make one tool-free request with a bounded output budget; the design does not specify what to do if the provider does not advertise per-request output caps.
- Implemented: Require the resolved provider to advertise `GenerationOptions.max_tokens`; otherwise return an actionable error before dispatch. Use a larger bounded cap for providers that advertise per-request reasoning effort.
- Why: Unadvertised overrides can be ignored, and the title model must not receive an unbounded request. The reasoning capability is a conservative signal that the model may share output and reasoning tokens under the cap.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: Resolved by the user's decision (b), applied by the reviewer. The fail-closed refusal (`TitleError::OutputLimitUnsupported`) is removed. `AgentConfig::build_session_title_provider` builds the title snapshot, in both the `remote` (`build_local_provider_snapshot`) and non-`remote` (`build_provider_snapshot`) variants, with the build parameter `max_tokens = CONFIG_MAX_TOKENS` (2048, `session_title.rs`) through `ProviderRequest::with_params`, the same callpath as `DelegationSummarizer::from_config`. Only the title snapshot receives these params; the chat provider's `initial_config` is unchanged (checked by `configured_provider_and_model_are_independent_of_chat`), and no user-facing key is added. Where the provider advertises a per-request cap, the request still sets 96 tokens (2048 if it also advertises reasoning effort). The 15-second deadline and title validation are unchanged. `rejected_model_result_still_accounts_for_usage` now uses a provider without a per-request cap and checks that its build config carries the cap and the request carries none; `regeneration_sends_only_bounded_visible_text` checks the build cap for a provider that has the per-request cap. design.md D2 records the rule. Superseded text of the original ruling, kept for the record: Fail-closed is safe and gives an actionable error, but only Anthropic, llama-cpp and mesh-hosted providers advertise `GenerationOptionSupport.max_tokens`. OpenAI, Codex, Google, Ollama, OpenRouter, xAI, DeepSeek, Groq, Mistral, Z.ai and Kimi report `GenerationOptionSupport::NONE`, so `[agent.session_title]` naming any of them can never produce a title. D1 lets the owner name any normally configured provider and does not limit which ones can be used, and `docs/docs/agent/configuration.md` does not mention this restriction. An existing callpath could avoid it: `DelegationSummarizer::from_config` passes `max_tokens` as a build parameter through `ProviderRequest::with_params`. That fallback has its own costs: the reasoning-aware cap cannot be chosen without the capability signal, and it relies on each provider honouring its config-level `max_tokens`. Options: (a) keep fail-closed and document the supported providers; (b) build the title provider with a config-level `max_tokens` (a single cap large enough for reasoning models) when per-request caps are not advertised; (c) bound such providers only by the 15-second deadline and the validation step. The owner keeps (b), with this limit: `crates/providers/codex/src/api.rs` omits `max_output_tokens`, so Codex sends no output-token cap on the wire. Codex and providers whose config schema drops `max_tokens` without applying a request-level cap are bounded only by the 15-second deadline and title validation.

## DEV-6: Cap the history scan independently of selected text
- Ref: task 2.2; design D2 and session-titles / Regeneration sends only bounded visible text
- Planned: Select up to three recent visible turns, with bounded message and part reads as well as a bounded payload.
- Implemented: Inspect at most 128 recent effective messages and project at most 32 stored parts and 32 text fragments per candidate message. A turn outside those bounds may supply less or no text. Top-level prompts and legacy user text delimit turns; steering messages do not start a turn and are not included.
- Why: Sparse or adversarially large transcripts must not require reading unbounded history. Restricting user inputs to prompt records and legacy text also avoids interpreting in-turn injected data as a new user turn.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Accepted, with a review fix. The fixed caps implement D2's bounded message/part reads, and stopping at the newest compaction request matches the repository's definition of effective history (`filter_to_effective_history`). Excluding steering only sends less text. However, the `legacy user text` rule also matched `inject_wait_message` (`crates/agent-runtime/src/agent/execution/wait.rs`). It stores delegation wait results as a user `Text` part inside the run, so those results were sent to the title model as a user turn and pushed a real turn out of the three-turn window. The extended `regeneration_sends_only_bounded_visible_text` reproduced this (`missing second turn is visible`). Plain user text now counts as a prompt only when the session's oldest user text/prompt message has no prompt part (sessions stored before prompt parts). That check reads from the start of the session's index order and stops at the first such message. The legacy path is covered by `rejected_model_result_still_accounts_for_usage`. Known limit, inside this deviation's stated bounds: a latest turn longer than 128 stored messages supplies no text, so regeneration may report no context. tasks.md 2.2 records the bounds.

## DEV-7: Do not claim a turn when no title job slot is available
- Ref: task 2.3; design D2; session-titles / Automatic generation is a one-shot background operation
- Planned: Attempt generation after the first eligible turn, without queuing work or exceeding the concurrency cap.
- Implemented: Try to reserve the title slots before doing any detached database work. If the pool is full, this turn does not claim or dispatch; a subsequent eligible turn can claim if none ever did.
- Why: This bounds even claim I/O and avoids adding an automatic backlog or delaying prompts.
- Contradicts a requirement or design decision: yes
- Status: resolved
- Ruling: Resolved by the reviewer. Leaving the claim for a later turn means generation can run after a turn other than the first eligible one, against the requirement "attempt generation after the first successfully completed interactive turn". A full pool is now handled as an attempt that fails before dispatch, like an unusable provider or unsupported effort: `AutomaticTitle::spawn` (`session_title.rs`) still spends the one-shot claim (a short detached write bounded by the 15-second deadline, outside the title slots), dispatches nothing and logs a safe debug line. There is still no queue, backlog or retry, model work stays capped at four jobs and one per session, and explicit regeneration remains available. The same path covers a session whose own title job is in flight. `automatic_failure_does_not_retry_on_later_turns` was extended and failed before the fix (two title requests); results are in tasks.md 2.3. Trade-off for the record: under saturation such a session keeps its fallback title until the user regenerates it.

## DEV-8: Verify the migrated claim with separate storage and runtime fixtures
- Ref: task 2.3; session-titles / Ineligible activity does not trigger generation
- Planned: Verify that loading or prompting a pre-upgrade session does not dispatch.
- Implemented: The runtime test pre-seeds the same durable claim that migration 0043 writes before reopening the actor and prompting it. The existing SQLite upgrade-parity test independently verifies the actual migration.
- Why: Reuses the isolated runtime and SQLite upgrade fixtures without adding a raw SQLite dependency to the runtime tests.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Accepted. `legacy_baseline_upgrade_matches_fresh_install` (`crates/agent-sqlite/src/session/sqlite_storage/tests.rs`) checks that upgraded rows, named and unnamed, have `automatic_title_claimed = 1`, and the runtime fixture reproduces that row state before reopening the actor, reading its title and prompting it; the test then confirms no title request. Together they cover the scenario without a raw SQLite dependency in the runtime crate. Recorded in tasks.md 2.3.

## DEV-9: Verify automatic dispatch after implementation
- Ref: task 2.3; AGENTS.md focused red/green test policy
- Planned: Run the regression tests against the previous runtime before applying automatic dispatch.
- Implemented: Verified automatic dispatch with the new implementation in place. Initial failures exposed fixture problems, not the absence of the feature.
- Why: The dispatch and actor fixtures were developed together; the remaining validation time went to exercising the peer and delegation fixtures and checking later tasks.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: Resolved by the reviewer. With the parent's runtime sources (`session_actor.rs`, `session_title.rs`, `messages.rs`, `mod.rs`, `handle/send_agent_config.rs`) and the new tests, `first_eligible_turn_gets_a_title_without_delaying_chat` and `automatic_failure_does_not_retry_on_later_turns` failed (no title request started) and `ineligible_activity_does_not_trigger_generation` passed, as a no-dispatch test must. With this change all three pass. Recorded in tasks.md 2.3.

## DEV-10: Exercise the regeneration effort at the request seam
- Ref: task 2.5; D1-D2; session-titles / Both generation paths use the configured title effort; Unsupported title effort preserves the existing title
- Planned: Exercise automatic generation and explicit regeneration with the title override.
- Implemented: Run an actual automatic turn and invoke the same recent-history generation path that regeneration will call, without invoking an ACP method or running the replacement commit.
- Why: ACP registration and regeneration commits are tasks 3.1 and 3.2. The request seam verifies provider options and errors without implementing those tasks out of order.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Accepted. D1 puts the override on the shared request path, and both `commit_automatic` and `generate_from_recent_history` reach the one `TitleJob::generate`, which sets `GenerationOptions` and checks the capability before dispatch; the tests check the captured effort, the unchanged chat effort, the missing capability (no request) and a model rejection (one request, no retry, title unchanged, no patch). Regeneration's ACP method and commit belong to 3.1 and 3.2. tasks.md 3.2 now requires regeneration to call `TitleJob::generate_from_recent_history`, so the verified seam is the one it uses.

## DEV-11: Verify the ACP regressions after implementation
- Ref: tasks 3.1 and 3.2; AGENTS.md focused red/green test policy
- Planned: Run the new ACP regressions against the previous runtime before verifying the implementation where feasible.
- Implemented: Ran the exact focused suites with the ACP dispatch and revision-checked replacement in place. Did not run a pre-implementation negative control.
- Why: This worktree had a cold target directory, and the remaining session budget went to completing the required facade and runtime verification rather than rebuilding the pre-change runtime.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: Resolved by the reviewer. With the parent's runtime sources (`handle/ext.rs`, `handle/ext_session_ops.rs`, `handle/send_agent_config.rs`, `session_title.rs`, `control/capabilities.rs`) and the new tests, all three 3.2 tests failed (`0 passed, 3 failed`) and the 3.1 tests failed (`1 passed, 6 failed`; the passing one is the unsupported-store negative case added in review, which must hold before and after). With this change all pass. The review also added the missing profile-routing and unsupported-store advertising tests. Recorded in tasks.md 3.1 and 3.2.

## DEV-12: Combine desktop title actions
- Ref: task 4.1; design D4; session-titles / Desktop menus combine title actions in one entry
- Planned: Offer separate Edit title and Regenerate title menu entries with separate dialogs.
- Implemented: Offer one Edit title row with a trailing Regenerate title icon button. The button immediately regenerates without a dialog, stays visible but disabled when unsupported, and is disabled while pending. The title surfaces show a spinner until the owner responds; failures use a notification and preserve the title.
- Why: The owner chose one menu entry and direct regeneration; the existing editor and its reset behavior remain unchanged.
- Contradicts a requirement or design decision: no (the spec and D4 were updated by owner decision)
- Status: accepted
- Ruling: owner decision, 2026-12-07.
