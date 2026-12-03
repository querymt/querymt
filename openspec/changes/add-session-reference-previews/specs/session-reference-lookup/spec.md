# Spec Delta

## Purpose

Defines how clients resolve exact session UUIDs without loading a session, and how they optionally read a bounded last-turn excerpt from an authorized owner.

## ADDED Requirements

### Requirement: Exact session reference lookup
QueryMT SHALL advertise `querymt/session/lookup` in `querymt/capabilities.methods`. It SHALL accept 1 to 64 full hyphenated UUIDs in `sessionIds`, normalize case, and return one result per distinct UUID in input order. Metadata-only lookup SHALL resolve local sessions and saved remote bookmarks, without listing, loading, reading history, contacting peers, or starting runtimes.

#### Scenario: An exact batch resolves unloaded sessions
- **WHEN** a metadata-only request contains unloaded local root, fork, and delegate IDs plus a saved remote bookmark, with one UUID repeated in different case
- **THEN** it returns one `found` entry per distinct ID with `sessionId`, nullable `title` and `cwd`, `location` (`local` or `remote`), optional `forkOrigin`, and remote owner ID and optional label for remote entries
- **AND** it does not read history, list sessions, contact a peer, open a session, or include `lastTurn`

#### Scenario: Missing and conflicting IDs do not fail a batch
- **WHEN** a batch contains an unknown or unauthorized ID, a visible local/bookmark collision, and a valid target
- **THEN** the first returns `notFound`, the collision returns `ambiguous`, and the valid entry returns `found`
- **AND** unresolved entries do not reveal target metadata and a storage failure is not reported as a miss

#### Scenario: Invalid lookup request is rejected
- **WHEN** `sessionIds` is empty, oversized, malformed, or contains a prefix instead of a UUID, or `includeLastTurn` is true with anything other than one ID
- **THEN** the request fails with invalid params before storage or mesh work

### Requirement: Last completed turn excerpt
For a single ID with `includeLastTurn: true`, QueryMT SHALL return optional `lastTurn` metadata for the latest successfully completed conversation run in visible history. It SHALL use only the opening user prompt and final user-visible assistant reply of that same run, rendered as plain text with collapsed whitespace. It SHALL NOT invoke a model, activate a session, or return raw events or non-conversation content.

#### Scenario: Preview pairs the prompt and final reply of the latest completed run
- **WHEN** the latest completed run includes steering, tool calls, reasoning, and a final answer, and a newer run is active, failed, cancelled, or maintenance-only
- **THEN** the preview contains `completedAt` and the opening prompt and final reply excerpts of the completed run, not content from the newer run or intermediate steps
- **AND** excerpts exclude attachments, tool inputs and outputs, and reasoning, and preserve the whitespace-collapsed text if it fits within 140 and 280 Unicode scalar values respectively
- **AND** a longer excerpt keeps approximately equal parts from its beginning and end, joined by a single U+2026 ellipsis counted within the limit

#### Scenario: History rewrite removes an obsolete preview
- **WHEN** undo hides the latest completed run before a preview is read
- **THEN** the preview describes the last completed run still visible, or is null if none remains
- **AND** a conflicting rewrite during the read never returns hidden text

#### Scenario: Preview unavailable still returns metadata
- **WHEN** a session has no eligible text, or the latest completed run cannot be identified and read within the preview budget
- **THEN** the response still returns the session metadata with `lastTurn: null`, without falling back to a full history read or guessing an older turn

### Requirement: Status in the glance response
A found preview-mode response MAY include `glanceStatus` separately from `lastTurn`. It SHALL report archived, resolved, and pinned only when known, and summarize the current task plan with done, active, and total counts when available. It SHALL report task status even when no completed turn is available, and SHALL NOT return task descriptions. Metadata-only lookup SHALL omit this projection and SHALL NOT perform status or plan reads for it.

#### Scenario: A session with tasks but no completed turn
- **WHEN** preview mode reads a session with a persisted lifecycle and task plan but no eligible completed turn
- **THEN** it returns lifecycle flags, pin state when supported, and task counts, with `lastTurn: null`

### Requirement: Owner-authorized mesh preview
For a mesh-routed bookmark, QueryMT SHALL request a fresh excerpt only from its recorded owner and SHALL require the owner's current session history-read authorization. It SHALL enforce a short deadline and SHALL NOT use a local history mirror as a fallback or search peers for an unknown owner.

#### Scenario: Authorized remote preview contacts only the owner
- **WHEN** a preview is requested for a saved bookmark and its reachable owner grants history access
- **THEN** exactly one bounded owner request returns the same short excerpt shape as a local lookup without transferring history events or attaching to the session

#### Scenario: Unavailable owner leaves a title-only result
- **WHEN** the recorded owner denies access, is offline, lacks preview support, or exceeds the deadline
- **THEN** the bookmark metadata remains available and `lastTurn` is null, with no cached or mirrored excerpt returned
- **AND** an ID with no local record or bookmark does not trigger mesh discovery
