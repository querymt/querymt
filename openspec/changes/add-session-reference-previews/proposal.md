# Proposal

## Why

A session UUID in a GPUI transcript should be an actionable reference: the reader can identify the target, inspect its last turn, and open it without losing their place. This change specifies the complete feature, including the local GPUI port, whose current background delegate scan can be expensive on an unrelated UUID.

## What Changes

- Make verified full session UUIDs clickable in GPUI user messages and assistant replies, preserving the original text, formatting, selection, and copy. Leave unresolved IDs, code blocks, and existing links alone.
- Open verified targets in the current pane, support Back and Copy session ID, and identify local, remote, and delegated sessions in the tooltip.
- Add an advertised, read-only `querymt/session/lookup` ACP extension for batched exact UUID resolution. Replace the local draft's delegate-page fallback with metadata-only lookup, including the recorded owner for a saved remote bookmark.
- Start the hover card with archived/resolved status and a compact Quick Panel-style task progress bar and count, followed by title and location. After a short dwell, optionally show bounded plain-text excerpts from the latest completed turn. For a mesh-routed target, ask only the known owner and require the current history-read grant. If a preview is unavailable, keep the metadata and the link.

## Non-goals

- Prefix or fuzzy matching, searching unbookmarked peers, or querying every connected agent for IDs from transcript text.
- Model-generated summaries, live streaming previews, transcript loading for hover, or storage of preview text beyond the short-lived client cache.
- Changes to the old Svelte desktop, qmacp commands, standard ACP, or existing mesh grants.

## Capabilities

### New Capabilities

- `session-reference-lookup`: exact-ID ACP metadata lookup, opt-in last-turn excerpts, and owner-authorized remote previews.
- `session-reference-links`: discover, navigate, and preview session UUID links in GPUI transcripts.

### Modified Capabilities

None. Existing session load, history paging, and mesh sync requirements are unchanged.

## Impact

- `querymt-agent-protocol-types`: additive ACP request/response types. `querymt-agent-core`, `querymt-agent-sqlite`, and `querymt-agent-services`: bounded storage and preview projection; any new public storage trait hook has a conservative default. No schema migration is planned.
- `querymt-agent-runtime`: advertise and handle the extension for local sessions. With `remote`, add an owner-side preview request under existing history authorization. Check the `querymt-agent` facade and mesh transport for feature and wire compatibility. Existing methods and older peers remain compatible; a peer without the new preview request supplies metadata only. Document the new extension and add an Unreleased changelog entry during implementation.
- `querymt-gpui`: native and wasm clients share lookup, cache, and hover behavior. No required follow-up in `querymt-desktop`, on mobile, or in Python bindings; existing consumers need not call the extension.
- No new dependencies, configuration keys, provider ABI changes, or plugin builds are expected.
