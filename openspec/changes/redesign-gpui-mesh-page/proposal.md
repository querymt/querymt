# Proposal

## Why

The Mesh page of QueryMT Desktop (`querymt-gpui`) is built around the agent's data, not the user's task. It opens on four counters and a strip of transport detail, stacks four sections (summary, remote sessions, nodes, invites), needs two switches before a peer's sessions show up, and expands each peer inline into a full sharing editor. Invites show raw IDs and wire status words, and the QR code hides behind a toggle.

More important, **there is no way to join a mesh**. The agent already implements `querymt/mesh/join`, `qmtcode --mesh-join=qmt://mesh/join/…` and the `querymt/mesh/joined` notification, but the desktop app never calls them. A person who receives an invite link has to know about a command-line flag, edit the agent's command line by hand and restart it.

## What Changes

- **Join a mesh from the app.** A Join dialog takes an invite link (pre-filled from the clipboard, never joined without a click), previews the mesh name, inviter and expiry, then joins and shows each step. It is reachable from the Mesh page, from the "mesh off" state and from the command palette.
- **Mesh off becomes a two-way choice**: *Start a mesh* or *Join a mesh*. Either turns mesh on (restarting the bundled agent, with the existing confirmation when sessions are open).
- **Mesh on is reorganised around machines**: a one-line status header, the actions *Invite machine* and *Join with invite*, a *Machines* list, and *Pending invites* only when some exist. Peer ID, transport, relays and known-peer count move into a collapsible "Connection details" row under the status line; the four counters go away.
- **A machine opens in a modal dialog** instead of expanding inline. The existing per-direction sharing editor moves into it unchanged in behaviour; the per-machine "Show sessions" switch moves into it too.
- **Invite dialog**: choose an expiry, create, then the same dialog shows the link, a visible QR code and a Copy action. The invite carries the machine's hostname as mesh name, so the invitee sees what they are joining.
- **Invite links open the app.** A `qmt://mesh/join/…` link opened anywhere is delivered to the running app (or starts it) and opens the Join dialog with the link filled in.
- **Agent additions (`querymt/mesh/inspectInvite`, `querymt/mesh/leave`)**: preview an invite without joining it, and leave a joined mesh. *Leave mesh* is offered from a menu with a confirmation.
- **Palette entries** "Join mesh…" and "Invite machine…".
- **Films**: four HyperFrames demo clips (`mesh-join`, `mesh-invite`, `mesh-share`, and a re-shot `mesh-enable`) made from real rendered frames of the new UI.

## Non-goals

- Changing what a peer may use (grants, quotas, model selection) — only where the editor lives.
- Changing the invite wire format, signing or admission; mesh transport, relays or discovery.
- Per-invite permissions (roles, `can_invite`) in the UI; invites keep the agent's defaults.
- A web (wasm) build of link handling: the browser has no `qmt://` registration. The Join dialog still works there when a connected agent has mesh.
- Removing the global "Show remote sessions" switch (kept; it stays on the page, not in each machine's dialog).
- Mobile (`querymt-mobile-ffi`) changes.

## Capabilities

### New Capabilities

- `desktop-mesh-page`: how the desktop app presents mesh state and tasks: the off state, the machines list, connection details, pending invites, the machine dialog, and the Invite and Join dialogs with their progress and error states, plus the palette entries.
- `desktop-invite-links`: how `qmt://mesh/join/…` links reach the desktop app (running or not) and open the Join dialog without joining on their own.
- `mesh-invite-acp`: the ACP contract for joining and leaving: `querymt/mesh/inspectInvite` (preview, no side effect), the existing `querymt/mesh/join` outcome and errors, and `querymt/mesh/leave`, with capability advertisement.

### Modified Capabilities

<!-- None: no existing spec describes the Mesh page, `mesh/join` or invites. `mesh-access-acp` (in flight in `add-mesh-peer-access`) is untouched. -->

## Impact

- **`querymt-gpui`** (native and wasm): `src/ui/mesh.rs` (rewritten layout), `src/ui/mesh_sharing.rs` (peer row moves to the dialog), new `src/ui/mesh_join.rs` and `src/ui/mesh_invite.rs` dialogs, `src/store.rs` / `src/store/mesh_*.rs` (join, inspect, leave state; invite with mesh name), `src/ui/keys.rs` (palette entries), `src/quick/instance.rs` and `src/main.rs` (link forwarding, native only), `src/film/` (clipboard seed, scripted join/inspect/invite answers, peers appearing after a join), packaging scripts (`scripts/package/macos.sh`, `linux.sh`, `packaging/windows/installer.nsi`) for the URL scheme, `demos/clips/`, `knowledge/ui.md`, `knowledge/agent-connection.md`, `demos/README.md`.
- **`agent-runtime`**: new `querymt/mesh/inspectInvite` and `querymt/mesh/leave` handlers, capability advertisement (`control/capabilities.rs`), `ext.rs` routing; the `remote` feature only.
- **`querymt-remote`**: expose invite inspection and the existing `leave_iroh_scope` to the runtime; no format change.
- **Wire shapes**: two new ACP ext methods and an optional `role` on the scopes of `querymt/mesh/status` (all additive). Older agents lack them: the app falls back to joining without a preview and hides *Leave mesh*. Nothing **BREAKING**.
- **Config / DB / plugin contract / Python bindings**: none. New persisted state: none beyond what the agent already keeps for joined meshes.
- **Installers**: registering the `qmt` URL scheme is a packaging change on each platform.
