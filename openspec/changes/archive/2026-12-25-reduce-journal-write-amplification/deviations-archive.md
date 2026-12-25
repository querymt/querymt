# Deviations archive

## DEV-1: Log reader stops at the first frame with foreign salts
- Ref: tasks.md 1.1, design D1
- Planned: count only frames whose salts match the log header.
- Implemented: the scan counts matching frames and ends at the first frame whose salts do not match, as SQLite's own recovery does. Checksums are not verified. Uncommitted trailing frames with matching salts are counted as pages (no commit).
- Why: after a log restart the stale frames lie behind the new ones, so both readings give the same set on a real log; stopping is the cheaper and the more faithful one.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer, 2026-12-23. Counting stops only at frames that would not be counted anyway, so the reader still counts only frames with matching salts, as planned. No requirement, API or test changes.

## DEV-2: Test of 1.4 also asserts the commit counts and empties the log first
- Ref: tasks.md 1.4
- Planned: assert B at most 80% of A; record the figures; report if A is not 9 commits.
- Implemented: the test additionally asserts A = 9 commits and B = 6 commits, and it runs `PRAGMA wal_checkpoint(TRUNCATE)` after creating the session, so the log of each run holds the step alone (the distinct-page counts are then those of the step). It also asserts 9 journal events in `session_seq` order and 2 stored messages for both runs, and prints the figures with `eprintln!`.
- Why: the task wants A's 9 commits checked and the distinct pages of the step, not of the setup.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer, 2026-12-23. The planned assertion and the figures are unchanged. The extra assertions are stricter: a change in A's commit count now fails the test instead of needing a report, and task 2.2 depends on those numbers staying the same. Both runs get the same truncation, so it does not bias the ratio. tasks.md 1.4 already names DEV-2.
