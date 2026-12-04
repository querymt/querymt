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
