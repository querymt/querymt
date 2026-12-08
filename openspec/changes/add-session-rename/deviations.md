# Deviations

## DEV-1: Share the persisted title lookup with load and replay
- Ref: design.md D1 and D3; tasks 1.1 and 1.2
- Planned: Add the optional naming capability and the narrow committed-write operation; use persisted title metadata for local load and replay.
- Implemented: Also expose an optional `SessionStore::get_session_title` backed by the same SQLite title projection as the write result. The public setter still returns only the timestamp, and the title and timestamp for a write are read before commit, not through the optional read operation after commit.
- Why: Load and replay need the same fallback and timestamp as the write. SQLite's catalog chooses initial intent by insertion order; a separate runtime lookup could choose a different snapshot or observe a different write.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The write result is still read inside the write transaction (`repo_session.rs` `set_session_name_with_title`); the read-only method serves load `_meta`, conditional replay and the owner-side mesh fallback (`owned_session_title`), which D3 already requires to read persisted state. No schema, FTS or migration change. design.md D1 now records the operation.

## DEV-2: Verify the Desktop entrance in the fake-ACP fixture
- Ref: tasks.md 3.1
- Planned: Check the entrance in the fixture, or open all three editors manually if the fixture cannot inspect the entrance setting.
- Implemented: The visual fixture enables motion and compares each editor's first rendered position with its position after the animation interval. No interactive Desktop launch was performed.
- Why: The dependency keeps the entrance setting private; observing the rendered editor tests the no-slide behavior in all three actual menu paths without connecting Desktop to a live agent.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `session_titles.rs` sets `DialogEntrance::None`, and the reviewer confirmed the fixture is a real guard: with `DialogEntrance::SlideDown` substituted, `all_three_menus_use_the_same_editor_and_target` fails with "the editor must not slide"; with `None` restored (byte-identical) it passes. tasks.md 3.1 now describes the fixture check instead of the manual fallback.

## DEV-3: Describe stdio coverage accurately
- Ref: tasks.md 2.1
- Planned: Exercise title dispatch over both WebSocket and stdio.
- Implemented: Kept the title-specific WebSocket test and identified the existing generic stdio extension dispatch test in the verification filter.
- Why: CodeRabbit 4850655920 identified the misleading wording; the owner requested a correction, not a new stdio test.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The owner asked for corrected wording and no stdio test. `_querymt/session/setTitle` is registered once in the shared handle extension table (`crates/agent-runtime/src/agent/handle/ext.rs:110`) that serves both transports, and `stdio_serves_underscore_prefixed_querymt_methods` covers stdio dispatch of that table, so the spec's stdio/WebSocket availability requirement still holds. tasks.md 2.1 already names the WebSocket-only title test and the generic stdio test.
