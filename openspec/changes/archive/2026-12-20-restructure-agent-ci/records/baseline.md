# Baseline

Base commit: `8f9b443da` (PR #1419, `chore/clippy_flags`); working branch `chore/refactor_ci` at `5d0b8f4a5` (adds only the openspec change).

## repository_knowledge --root . check (owner: #1419)

Built with `cargo build --locked -p querymt-agent --example repository_knowledge --features dashboard-server` (1m11s, warm cache).

```
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 107: record section:["Session storage and history","Where a session lives"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 10: record section:["Session storage and history"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 115: record section:["Session storage and history","Providers"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 12: record section:["Session storage and history","Storage traits"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 34: record section:["Session storage and history","Storage traits","Content store, journal keys and maintenance"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 60: record section:["Session storage and history","Storage traits","Deleting a session and its stored copy"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 82: record section:["Session storage and history","Three compaction layers"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent-services/knowledge/sessions.md: line 99: record section:["Session storage and history","Run leases and abandoned runs"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 10: record section:["Agent profiles"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 110: record section:["Agent profiles","Materialization and the runtime manager"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 129: record section:["Agent profiles","Reload"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 140: record section:["Agent profiles","Session binding"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 156: record section:["Agent profiles","Invariants"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 17: record section:["Agent profiles","Where the code lives"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 35: record section:["Agent profiles","Profile file format"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 45: record section:["Agent profiles","Catalog sources and listing"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 66: record section:["Agent profiles","Fingerprints"] relies on source that changed since acknowledgement
warning [evidence_changed] crates/agent/knowledge/profiles.md: line 73: record section:["Agent profiles","Provider modes and locks"] relies on source that changed since acknowledgement
exit 1
```

18 `evidence_changed` warnings: 8 in `crates/agent-services/knowledge/sessions.md`, 10 in `crates/agent/knowledge/profiles.md`. Owner: #1419.

## python3 scripts/check-agent-kernel.py (owner: #1419)

```
agent kernel check FAILED:
  - kernel production lines: 49644 exceed the budget 49643
exit 1
```

One line over the kernel budget (49644 against 49643). Owner: #1419.

## Last successful Test Agent run on dev

Run 50461798218 (push, `935804c72`, 2026-12-19): 7079 tests run, 7079 passed, 29 skipped (nextest summary of the Tests job).

## Statement

This change does not fix any of the findings above (proposal.md, Non-goals). Both belong to #1419; the `knowledge` and Kernel boundary jobs are expected to fail on this change's pull request until #1419's fixes are in the base.
