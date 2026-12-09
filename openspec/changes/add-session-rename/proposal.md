# Proposal

## Why

Session lists often show a clipped first prompt, which makes related conversations hard to tell apart. Users need to name a session and return it to its default title without opening the transcript. This splits the manual editing part of PR querymt/querymt#1322 from model-generated titles, which need a separate design for services outside profiles.

## What Changes

- Add the discoverable ACP extension `_querymt/session/setTitle` for editing or resetting a locally owned session's title, including stored sessions that are not open. Persist the name using existing storage and return the committed effective title and activity time.
- Show the saved name before the initial-intent fallback in owner-side mesh list and lookup results. Publish the effective title after commit, including the fallback when a reset reveals one.
- Add one **Edit title** entry to the QueryMT Desktop (GPUI) sidebar, Sessions list and session header menus for supported local sessions. Use one editor with save, cancel and reset, and keep the catalog, header and quick open in sync with committed results and live updates.
- Add `qmacp set-title` for renaming or resetting a local session through the same advertised ACP extension.

## Non-goals

- Generated titles, automatic generation, regeneration over ACP or in the UI, `[agent.session_title]` configuration, title providers and title accounting.
- Title revisions or claims, storage migrations, or changes to what existing session search indexes.
- Renaming remote sessions through a peer or changing Tauri, mobile or TUI clients.

## Capabilities

### New Capabilities

- `session-rename`: Manual edits and resets, effective-title read and notification behavior, and the GPUI editor.

### Modified Capabilities

None. The existing `acp-session-updates` patch contract remains in place.

## Impact

- `querymt-agent-core`, `querymt-agent-sqlite`: Add optional Rust store support for returning the committed effective title and timestamp from the existing name write. Preserve existing setter signatures, SQLite schema and search index.
- `querymt-agent-runtime`: Add `querymt/session/setTitle` to control capabilities for naming stores, and expose `_querymt/session/setTitle` over ACP. Add `_meta.title` and `_meta.updatedAt` to local ACP loads on naming stores without changing the typed history snapshot. Owner-side list and lookup projection changes are behind `remote`; local renaming does not require `remote`. `querymt-agent` covers the stdio and WebSocket entry points (`dashboard-server` in tests).
- **Behavior change (mesh reads only):** Owner-side mesh list, lookup and resume results show a saved name before the initial-intent title. This also affects names that main already writes (worktree handoff, successor sessions and the facade API), not only new manual names. `LocalAgentHandle::set_session_title` has no caller on main, so no client has observed its null reset event; publishing the fallback instead fixes a latent bug, not a released contract. No existing method or field is removed. Document the wire contract in `docs/docs/agent/api_reference.md` and the mesh display change in `CHANGELOG.md` under Unreleased.
- `querymt-agent-session-core`, `querymt-gpui` (native and WASM): Preserve title field presence in client projection and reuse the ACP result and update paths for all three menus. No TOML/JSON configuration, hooks, middleware, provider or plugin ABI, Python/mobile FFI, typeshare or mesh DTO changes.
