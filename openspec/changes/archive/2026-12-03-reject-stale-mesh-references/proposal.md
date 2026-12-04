# Proposal: Reject stale mesh references and recover from them in one way

## Why

A reference to an actor on another node is a peer id plus a sequence number, and the sequence counter restarts at 0 in every process. After a node restarts, references held by its peers can resolve to a different actor. The receiving node then answers "unknown message", which every caller reads as "that node runs an older build". Observed on 2026-12-03 after a restart of a session owner at 06:15:11Z:

- a provider host kept relaying a dead stream to the restarted node every ~300 ms for the whole reconnect grace (default 120 s), logging `mesh request has no guarded route` each time;
- `session/load` of an older session failed with `remote_transfer_failed ... unknown message 'querymt::GetEventStreamSince'`, and no retry could succeed until the attaching agent was restarted;
- the attaching agent recorded the owner as lacking chunked history transfer for the rest of its process.

The compatibility fallbacks that misread this error are no longer wanted: the mesh is experimental and all nodes are upgraded together.

## What Changes

- A request addressed to a reference that no longer denotes the addressed actor is refused as "actor not running", never as "unknown message". This covers a reference that now belongs to an actor of another kind, and a session reference that now belongs to another session.
- **BREAKING** Every request to a session on another node carries the session id it is meant for; the owner refuses a request whose session id is not its own.
- **BREAKING** A node with access policy serves session requests only over the sharing protocol. A session request in the legacy wire format carries no session id and is refused, whatever the sender's grant.
- A stale session attachment is replaced once and the failed request repeated, through one recovery path shared by session loads and session operations.
- When the connection to a session owner is lost, attachments to it are marked unverified. The next use of such an attachment first confirms with the owner that the session and its live event delivery still exist, and replaces the attachment if not.
- **BREAKING** A protocol mismatch from another node has one meaning: the two nodes run incompatible builds. It is reported as such, is never retried and never selects a fallback.
- **BREAKING** Chunked transfer is the only way another node reads session events. The paged and whole-stream history requests, the paged fallback, the per-owner "no chunk support" memory and the `GetHistory` fallback for user prompts are removed.
- A reused attachment asks the owner for history authorisation once per load instead of twice.
- A provider host stops relaying a stream as soon as the receiving node reports that the stream's receiver no longer exists, instead of retrying for the reconnect grace.
- A node withdraws a session's provider stream receivers when the session stops, so receivers do not accumulate for the life of the process.
- Log lines of unrelated tasks no longer appear inside a remote chat stream's setup span.

## Non-goals

- Removing the legacy wire protocol and the mesh mode without access policy; see `remove-legacy-mesh-protocol`.
- Making actor ids unique across process restarts. kameo 0.22.2 offers no hook to seed its counter, so this needs an upstream change.
- Reattaching a watched session on its own when its owner comes back. An unverified attachment is checked on its next use, not in the background.
- Changing which session operations may be replayed after a failure whose delivery is unknown.
- Withdrawing the stream receivers of provider calls that belong to no session. There is at most one per provider host.
- Changing grants, quotas or model passes.

## Capabilities

### New Capabilities

- `mesh-actor-references`: what a node answers when a peer uses a reference that no longer denotes the addressed actor, how the holder of a stale session attachment recovers, and how a protocol mismatch is reported.

### Modified Capabilities

- `remote-session-sync`: chunked transfer becomes the only history transfer between nodes; support for owners without it is removed; a reused attachment sends one history authorisation request per load.
- `remote-stream-relay`: a relay whose receiver no longer exists ends at once; a session's stream receivers are withdrawn when the session stops.

## Impact

- `querymt-remote` (`kameo-mesh`): ingress route registry records the actor kind per exported actor; provider host relay keeps the kind of a send failure; span handling in the remote chat provider. New public Rust API: `release_session_stream_receivers`, which withdraws a session's provider stream receivers. No existing public API changes.
- `querymt-agent-runtime` (`remote`): **BREAKING** mesh wire shape of every session request (session id added), **BREAKING** removal of the session messages `GetEventStream` and `GetEventStreamSince` from the mesh, new attachment verification request, one recovery path for stale attachments, removal of the chunk-support cache and paged history fallback; a session releases its provider stream receivers when it stops. `SessionActorRef::Remote` changes shape (public Rust API of the crate, **BREAKING** for code that constructs or matches it).
- `querymt-agent` (`remote`): facade re-exports and downstream tests only.
- `querymt-agent-py`, `querymt-mobile-ffi`: rebuilt against the changed runtime; no binding API change.
- No change to ACP payloads, typeshare types, agent TOML/JSON config, hooks, middleware, the Extism plugin contract or the session DB schema. `querymt-gpui` needs no change.
- All mesh nodes must run a build with this change. A node on an older build fails session requests with the incompatible-build error.
- A mesh started without access policy (test helpers, provider-only embeddings) still delivers session requests in the legacy format, without the session id check. `remove-legacy-mesh-protocol` removes that mode.
- **Overlap with the in-flight change `add-mesh-peer-access`**: that change modifies `remote-session-sync / Older owners remain supported`, which this change removes, and its open task 2.4 implements the paged fallback. Its requirement `mesh-peer-access / Legacy requests to upgraded hosts require Full access` no longer holds for session requests. Its delta and tasks must be updated when this change is applied.
- `CHANGELOG.md` Unreleased entry and `docs/docs/agent/mesh.md` (reconnect and mixed-version sections).
