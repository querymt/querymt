# Session Rename

## ADDED Requirements

### Requirement: ACP requires a valid title or explicit reset
`_querymt/session/setTitle` MUST receive `sessionId` (a non-blank string) and `title` (a string or explicit `null`). A string MUST NOT contain control characters or line separators, including U+2028 and U+2029, even at the edges. After trimming surrounding whitespace it MUST contain 1-80 Unicode scalar values and SHALL be stored as plain text.

#### Scenario: Invalid title requests do not change state
- **WHEN** the request omits a required field, supplies an invalid type, a blank ID, an empty-after-trim title, a title containing a control character or line separator, a title longer than 80 Unicode scalar values, or an unknown session ID
- **THEN** the request fails without a name write or a metadata update
- **AND** a valid 80-scalar title is accepted even if its UTF-8 encoding exceeds 80 bytes

### Requirement: The local owner commits the manual title change
The local owner SHALL use the session's existing binding without requiring a live actor. A `null` request SHALL clear the stored name, not the initial intent. Success SHALL return the committed effective `title` (string or `null`) and persisted RFC 3339 `updatedAt`. Neither operation SHALL invoke a model or change intent or transcript content. The agent MUST reject remote bookmarks and location conflicts without forwarding a mutation.

#### Scenario: An unloaded local session can be renamed and reset
- **GIVEN** a stored local session with an initial-intent title and no live actor
- **WHEN** a client saves a title with surrounding spaces and later sends `title: null`
- **THEN** the save returns the trimmed name and the reset returns the original fallback, each with its persisted `updatedAt`, without opening an actor or changing intent or transcript content

#### Scenario: The bound local owner performs the rename
- **GIVEN** a session bound to a local profile behind a front handle
- **WHEN** the client asks the front handle to rename the session
- **THEN** the stored mutation and its metadata publication run through the bound owner, not the front handle's default runtime

#### Scenario: Remote bookmarks and location conflicts cannot be renamed
- **WHEN** a save or reset targets a remote bookmark or an ID present both locally and as a remote bookmark
- **THEN** the connected agent rejects the request without writing to either session or forwarding a mutation to a peer

### Requirement: ACP advertises renaming only on naming stores
QueryMT SHALL advertise `querymt/session/setTitle` in the control `methods` list only when the session store supports naming. The wire method `_querymt/session/setTitle` SHALL be available over stdio and WebSocket on naming stores and return method-not-found on unsupported stores.

#### Scenario: Capability advertisement follows storage support
- **WHEN** a client checks the control capabilities and calls the extension against stores with and without naming support
- **THEN** only the naming store advertises `querymt/session/setTitle`, and the unsupported store returns method-not-found

### Requirement: qmacp can rename and reset a local session

`qmacp set-title SESSION_ID` MUST require exactly one of `TITLE` or `--reset`. It MUST check that `_querymt/capabilities` advertises `querymt/session/setTitle` before sending the mutation.

#### Scenario: qmacp reports the committed title for rename and reset
- **WHEN** a caller supplies a title or `--reset` to a supporting server
- **THEN** qmacp sends the title string or explicit `null`, respectively, and prints `ok: true` with the server's effective `title` and persisted `updatedAt`
- **AND** a server rejection uses qmacp's existing RPC error envelope

### Requirement: List and lookup prefer the saved name
The effective title SHALL be the persisted name when present, otherwise the existing initial-intent display fallback, or null if neither exists. Local list and search results and owner-side mesh list, lookup and resume results SHALL use this precedence.

#### Scenario: The renamed title persists and is searchable
- **WHEN** a saved name is replaced and the store is reopened
- **THEN** the new name is searchable and appears in result rows; a term unique to the replaced name no longer matches
- **AND** after reset the fallback is displayed and searchable under the existing search rules

#### Scenario: Mesh reads show the owner's name before initial intent
- **GIVEN** an owner session with an initial-intent title
- **WHEN** the owner saves a name and a peer lists, looks up or resumes the session
- **THEN** the peer sees the saved name rather than the initial intent, and after the owner resets it a fresh read shows the fallback

### Requirement: Live title updates reflect committed state
After a successful rename or reset, QueryMT SHALL publish the committed effective title and activity time to attached clients via `session_info_update`. It MUST NOT echo reset's request null if a fallback exists or publish a title change for a failed write.

#### Scenario: Live and replayed metadata agree with persisted titles
- **WHEN** an attached session is renamed and then reset, both with and without an initial-intent fallback
- **THEN** the post-commit update, extension result, list result and subsequent load report the same effective title and persisted activity time, with an explicit null update only if no title remains
- **AND** a failed write produces no title update

### Requirement: Load and replay use persisted title metadata
Local `session/load` on naming stores SHALL return the persisted effective title and activity time in `_meta.title` and `_meta.updatedAt` without changing the typed history snapshot. Replay SHALL use the persisted metadata for a patch it would already emit and SHALL NOT synthesize a patch just because the session was loaded.

#### Scenario: Replay corrects stale metadata without adding patches
- **WHEN** a client loads a local session whose journal has stale metadata, or one whose journal has no metadata patch
- **THEN** the response carries the persisted effective title and activity time in both cases
- **AND** replay of the journal with stale metadata emits its metadata patch with the persisted values, while replay of the journal without one emits no metadata patch

### Requirement: Desktop menus offer one entry for supported local sessions
QueryMT Desktop SHALL show exactly one **Edit title** entry in each of the sidebar, Sessions list and open-session header menus, and only for a local session whose connected agent advertises `querymt/session/setTitle`.

#### Scenario: Unsupported desktop sessions have no edit entry
- **WHEN** the session is a remote bookmark, has a conflicting location, or the connected agent does not advertise naming support
- **THEN** none of the three menus offers **Edit title**

### Requirement: Desktop uses the same title editor in every menu
The editor SHALL open without sliding, prefill the effective title (empty if none), save on Enter, and reset with explicit `null`. Escape, backdrop, close and Cancel SHALL dismiss it even while saving. One store command keyed by agent and session SHALL keep the request running and reject duplicate submissions. Failure SHALL show an error only in an open editor and SHALL NOT display the draft as the session title.

#### Scenario: All three menus use the same editor and target
- **WHEN** the user opens **Edit title** from the sidebar, Sessions list or session header
- **THEN** the same editor opens without sliding, with the current effective title, and Enter submits the edit to that session on that agent
- **AND** the reset action sends `title: null` to the same target

#### Scenario: Cancel and failed saves preserve the displayed title
- **WHEN** the user presses Escape before submitting, or a submitted save or reset fails
- **THEN** cancellation sends no request, an open editor shows the failure reason, and neither replaces the displayed title

### Requirement: Desktop projects committed titles instead of drafts
Desktop SHALL update catalog rows, header and quick open from the successful extension result and live `session_info_update` for the same agent and session without reopening it. The result MUST also update the catalog for an unopened session. An omitted title SHALL leave the title alone; explicit `null` SHALL clear it and use the existing untitled display.

#### Scenario: Committed results and live patches refresh title surfaces
- **WHEN** a local edit commits or another client changes the title and a live update arrives
- **THEN** the affected rows, open header and quick open agree with the committed title, and a result for an unopened session refreshes its catalog and quick-open entry

#### Scenario: Omission and explicit null have different effects
- **GIVEN** a loaded session with a displayed title
- **WHEN** a metadata update omits `title`, then another explicitly sets it to `null`
- **THEN** the first leaves the title alone and the second clears it, including in the header and catalog

### Requirement: A newer observed title patch takes precedence over a stale read
Desktop SHALL NOT restore an older title from a delayed result or read started before a newer observed title update.

#### Scenario: Older reads do not replace a newer title patch
- **WHEN** a catalog or session load read or an edit reply overlaps receipt of a newer live title patch
- **THEN** delivery of an older title in that read or reply does not roll the visible title back
