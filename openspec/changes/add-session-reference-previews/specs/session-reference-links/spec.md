# Spec Delta

## Purpose

Defines how GPUI renders, opens, and previews verified session UUID links in conversation text while leaving unrelated IDs inert.

## ADDED Requirements

### Requirement: Verified transcript links
GPUI SHALL link standalone full hyphenated UUIDs, case-insensitively, in rendered user messages and assistant replies, including inline code. It SHALL leave UUID fragments, UUIDs embedded in larger identifiers, code blocks, and existing links unchanged. Unverified references SHALL remain plain text, with no change to the original message, formatting, or copy behavior.

#### Scenario: Only verified UUIDs become links
- **WHEN** a transcript contains known and unknown UUIDs in prose, a known UUID in inline code, and known UUIDs inside an existing link and a fenced code block
- **THEN** only the verified prose and inline-code references become new links, and their displayed text is unchanged

#### Scenario: Copying the transcript preserves the original text
- **WHEN** a verified reference appears in emphasized text, inline code, or a Markdown table and the user copies selected text or the table source
- **THEN** the original casing, content, and applicable Markdown are preserved, with no internal link URL copied in place of the UUID

### Requirement: Deterministic reference target
GPUI SHALL prefer a verified target on the transcript's owning connection. Only if that connection does not identify a target or report a conflict SHALL GPUI use a unique already-known target from other connections. GPUI SHALL leave a conflicting UUID inert and verify its target again before navigating. Opening a reference SHALL use the normal pane and session access rules.

#### Scenario: Owning connection wins without guessing across connections
- **WHEN** the same UUID is known on several connections, or its owning connection reports a local/bookmark collision
- **THEN** GPUI opens the owning connection's verified target if there is one, otherwise leaves ambiguous references as plain text

#### Scenario: A reference opens in the existing pane
- **WHEN** the user clicks a verified reference or chooses Open session from its menu
- **THEN** the pane opens the target via its existing session-open path and Back returns to the source
- **AND** right-click offers Open session and Copy session ID, which copies the UUID rather than an internal URL

#### Scenario: A missing target or self-reference does not change navigation
- **WHEN** the target disappears before activation, or the reference points to the session already in the pane
- **THEN** activation does not switch the pane or add a Back entry

### Requirement: Batched metadata discovery without listing
GPUI SHALL reuse known session metadata before sending batched exact lookups for unknown UUIDs to the transcript's owning connection. It SHALL deduplicate overlapping demands and SHALL NOT send the IDs to other connections, scan session pages, or load candidate sessions. If lookup is unavailable, known links SHALL still work.

#### Scenario: Rendered messages share exact discovery
- **WHEN** two rendered messages mention overlapping unknown UUIDs on an agent that advertises lookup
- **THEN** the owning connection receives metadata-only batches with no duplicate in-flight ID, and positive results update links without a session list or load
- **AND** resolving a reference does not add the target to the sidebar

#### Scenario: An older agent keeps known references usable
- **WHEN** an agent does not advertise lookup and a transcript contains both known and unknown UUIDs
- **THEN** the known IDs remain links and the unknown IDs remain plain text, with no lookup or catalog scan

### Requirement: Glance status row
GPUI SHALL show the title first, then a single row containing location, tasks, and icons for known resolution, archive, and pin states. It SHALL use distinct icons for `Local` and `Remote: <host>` and ellipsize a long host label before displacing status indicators. A nonempty plan SHALL show a compact progress bar and completed/total count; no tasks and unknown tasks SHALL be distinct.

#### Scenario: Lifecycle and task progress are independent
- **WHEN** a referenced session is unresolved, archived, and pinned with all its tasks completed
- **THEN** the row below the title independently shows open, archived, and pinned icons and a full task bar with its count
- **AND** a missing plan or unavailable metadata does not appear as completed tasks

### Requirement: Hover loads preview on demand
GPUI SHALL show already-known status, title, and location without waiting for history. After sustained hover it SHALL fetch current status and the optional last completed turn in one request. It SHALL render excerpts as non-interactive plain text with distinct theme colors for the `You` and `Agent` labels and section markers. Preview failure SHALL NOT delay or disable navigation.

#### Scenario: The title identifies the kind of target
- **WHEN** a verified reference points to a local session or a remote session with a long host label
- **THEN** its tooltip shows the title or existing fallback first, followed by the location label and icon, with the remote label shortened to keep the progress and status icons on a single line

#### Scenario: Only a sustained hover requests a preview
- **WHEN** the user briefly crosses a link, then hovers over it long enough for the preview delay
- **THEN** the brief pass sends nothing, the sustained hover shows metadata immediately and sends at most one preview request per target at a time, and the tooltip shows a preview only if one is available

#### Scenario: A late response cannot update another tooltip
- **WHEN** the pointer leaves a link or switches targets before its preview response arrives
- **THEN** that response neither reopens the old tooltip nor adds its excerpt to the other target

### Requirement: Preview freshness and access
GPUI SHALL reuse a complete, current local turn or a fresh in-memory local preview. It SHALL invalidate affected entries on known completion, history rewrite, deletion, or connection change. Preview text for a mesh-routed target SHALL be reusable only within the active hover; a new hover SHALL recheck owner access and SHALL NOT show a previously authorized excerpt while checking.

#### Scenario: A local preview is reused until invalidated
- **WHEN** the user returns to a link within its local preview lifetime, then a later turn completes, history changes, the session is deleted, or the connection changes
- **THEN** GPUI avoids a duplicate read while the preview is current and does not display the old excerpt after invalidation

#### Scenario: A renewed remote hover rechecks permission
- **WHEN** a mesh-routed tooltip was authorized, the pointer leaves, and the owner then revokes access before another hover
- **THEN** the next hover requests fresh permission and shows title and location only, without reusing the old excerpt
