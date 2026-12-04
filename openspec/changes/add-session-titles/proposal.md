# Proposal

## Why

Session lists often display a clipped first prompt, which makes related sessions hard to distinguish and search. Let the agent generate a short descriptive title with an explicitly configured model, and let users regenerate or edit it without opening the transcript.

## What Changes

- Add an optional `[agent.session_title]` internal model service with its own provider, model, and optional reasoning effort. Generate once in the background after the first eligible turn; never inherit the session's chat settings. Keep the existing fallback while no generated or manual title is available.
- Offer **Regenerate title** and **Edit title** in QueryMT Desktop session action menus. Regeneration is explicit; editing and resetting a manual title do not call a model.
- Persist generated titles separately from manual names and planning intent. Give manual names precedence, and use the persisted effective title for listing, search and live metadata.
- Add discoverable QueryMT ACP operations for manual edit/reset and regeneration on sessions owned by the connected agent. Continue using standard `session_info_update` for title changes.

## Non-goals

- No new daemon, generic model-service framework, provider plugin, agent turn, or title-generation tool.
- No automatic backfill, per-session ACP settings toggle, peer-to-peer title mutation, or separate Tauri/mobile/TUI changes. A client can request regeneration; provider selection and automatic-generation policy stay on the owner.

## Capabilities

### New Capabilities

- `session-titles`: Internal model selection, title persistence and precedence, client mutations and desktop actions. The existing `acp-session-updates` metadata contract continues to apply unchanged.

### Modified Capabilities

None.

## Impact

- `querymt-agent-runtime` and `querymt-agent`: Add typed TOML/JSON configuration, profile/build wiring and ACP handlers for stdio and WebSocket (`api`, `dashboard-server` in facade tests). Use existing provider resolution with OAuth/plugin support where enabled; `remote` paths enforce owner boundaries and report the owner's effective title. No hook or middleware contract change.
- `querymt-agent-core`, `querymt-agent-sqlite`: Add a title-state storage contract and a forward SQLite migration; retain existing names and intent snapshots. No new required method for other storage implementations.
- `querymt-agent-protocol-types`, `querymt-agent-services`: Add an auxiliary accounting purpose. Ledger consumers that exhaustively match purpose values need updating; no new provider, Extism, Python binding or typeshare contract.
- `querymt-gpui` (native and WASM): Use the same ACP operations and state projection from the sidebar, session list and session header. Keep the existing client/agent boundary.
- **BREAKING (downgrade / closed-enum consumers):** The session DB migration is forward-only. Accounting records from opted-in title generation can contain a new purpose, `session_title`. No existing ACP method or payload is removed or made required. Record these changes and the opt-in config in Unreleased.
