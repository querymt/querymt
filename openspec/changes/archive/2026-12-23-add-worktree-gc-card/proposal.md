# Proposal

## Why

`/worktree gc [--dry-run]` was added by `retire-delegate-worktrees`, but QueryMT Desktop has no card for its reply and shows the raw JSON. A dry run on this repository returned 85 entries, so the JSON does not answer what the user asks before a collection that deletes worktrees: what goes, what stays, and why.

## What Changes

- A successful `/worktree gc` reply is shown as a report card in the QueryMT Desktop transcript (desktop, web and the quick panel) instead of JSON:
  - a headline with the number of worktrees per outcome, and a `dry run` mark when nothing was changed;
  - one section per outcome (removed, checkout missing, refs expired), and one per reason for the worktrees that were kept;
  - for a kept worktree, the detail the agent gave, and whether it was archived on the way;
  - the note of the reply as a note under the report.
- Sections of a large report start collapsed, and an open section lists a limited number of worktrees before "N more worktrees".
- A report without entries reads `Nothing to collect`.
- A `gc` reply the card cannot count correctly (no list of entries, or an action it does not know) stays JSON.

No Rust API, config, ACP payload, database schema, Python binding or typeshare type changes. Nothing is breaking.

## Non-goals

- A button on a dry-run card that prepares the real collection. No reply card has commands today, and a dry run found in the history may be out of date.
- Changes to what `/worktree gc` does or replies.
- The `collection` line of a merge reply and of `accept_delegation_result`, which stays one line of text.
- The `commits` list a merge reply carries with `--keep-commits`, which the merge card does not show yet.
- The command palette and the slash menu: they list `gc` already, because subcommands come from the agent.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `desktop-worktree-replies`: adds the requirements for the `/worktree gc` reply (report, kept reasons, dry run, large reports, fallback).

## Impact

- Package `querymt-gpui` only, no feature flags: the reply decoding in `src/session/worktree_reply.rs`, a new card module under `src/ui/session_view/tool_cards/`, and tests.
- The wasm32 web build shares this code and is checked.
- Notes in `crates/querymt-gpui/knowledge/` with their evidence records, and an Unreleased entry in `CHANGELOG.md`.
- Builds on the reply defined by `retire-delegate-worktrees`, which is implemented and still an open change. This change's delta does not touch the capabilities of that one, so they can be archived in either order.
