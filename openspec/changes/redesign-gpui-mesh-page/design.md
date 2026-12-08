# Design

## Context

See `proposal.md` for motivation and `specs/` for requirements. This note covers how they are built and why.

What exists today:

- **Page**: `crates/querymt-gpui/src/ui/mesh.rs` `QmtApp::render_mesh` builds the summary tiles, the remote-sessions card, the Nodes card and the invites list in one function. `ui/mesh_sharing.rs` `render_sharing_nodes` / `peer_row` / `sharing_panel` expand a peer inline and hold all sharing editing (`SharingPage`, drafts, quota editor, `render_share_models_modal`).
- **Invites**: `AgentsStore::create_invite` / `revoke_invite` / `dismiss_invite` (`src/store.rs`) call `_querymt/mesh/createInvite`, `revokeInvite` and keep `AgentRuntime.last_invite` and `mesh_invites`. The app creates invites with no mesh name. `ui/mesh.rs` `INVITE_TTLS` and `create_invite` drive an inline form.
- **Mesh switch**: `src/store/mesh_toggle.rs` (`set_mesh_enabled`, `MeshSwitch`, `mesh_restart`) rewrites the bundled agent's command line (`src/local_agent.rs`) and reconnects; `ui/mesh.rs` `MeshConfirm` / `ask_mesh_switch` / `mesh_switch_notice` handle confirmation and the "Turning mesh on…" notice.
- **Live updates**: `src/store/mesh_live.rs` re-reads the mesh on `querymt/mesh/joined` and `peerExpired`.
- **Agent**: `crates/agent-runtime/src/control/mesh.rs` `join` (decodes `SignedInviteGrant`, `agent.join_mesh_invite`, sends `MESH_JOINED`), `agent/handle/remote_mesh.rs` `join_mesh_invite`, routing in `agent/handle/ext.rs`, advertisement in `control/capabilities.rs`. `crates/querymt-remote/src/invite.rs` `SignedInviteGrant::{decode, verify, to_url}` and `mesh_handle.rs` `leave_iroh_scope` already exist. `--mesh-join` on the command line uses the same join code (`crates/agent/examples/qmtcode.rs`).
- **Single instance**: `src/quick/instance.rs` (`forward`, `listen`, `Command`) already forwards `--quick` from a second launch to the first over a local socket.
- **Film harness**: `src/film/` (`scene.rs`, `agent.rs` `process_answer`, `mod.rs`) can restart a scripted bundled agent with `--mesh` and answer `_querymt/mesh/status|nodes|listInvites`. The `mesh-enable` clip uses it.

Constraints: the app builds for native and wasm32; `qmt://` handling and process restarts are native only. Agents older than this change lack `inspectInvite` and `leave`; the capabilities list is the only discovery mechanism (as for mesh access v1, `store/mesh_access.rs`).

## Goals / Non-Goals

**Goals:**

- One join path for every entry point (page button, off-state choice, palette, `qmt://` link) with one state machine.
- A page whose first screen answers "who is in my mesh and how do I add one".
- A redesign that leaves the sharing editor's behaviour, tests and store code alone: it moves, it is not rewritten.
- Films made from the same code as the app.

**Non-Goals:**

- No change to `MembershipToken`, `InviteGrant` or the wire version.
- No new persistent store in the app: join progress is in-memory; membership lives in the agent.
- No generic modal framework: dialogs follow the existing `MeshConfirm` / `render_share_models_modal` pattern.

## Decisions

### D1. One `JoinFlow` state machine in the store, not in the view

`AgentsStore` owns `JoinFlow` (like `mesh_switch`), with states `Editing { text, preview }`, `ConfirmRestart { sessions }`, `Restarting`, `Connecting { inviter_label }`, `Joined { outcome }`, `Failed { reason, message }`. The dialog is a pure projection of it, so the page button, palette, link receiver and film harness all call `store.open_join(text, cx)`.

As built, `JoinFlow { agent, text, preview, stage, pending_link, restarted }` holds the link and its preview as fields that survive every stage, and `JoinStage::{Editing, ConfirmRestart { sessions }, Restarting, Connecting, Joined, Failed(JoinFailure)}` carries the state of the diagram below; the inviter label is derived from the preview (`JoinFlow::inviter_name`) and the failure is typed (`JoinFailure`, with the agent's message only for `Other`) (DEV-1).

*Why*: the join crosses a restart of the agent (the connection, and with it any view-held request, is replaced), and a link can arrive while the page is not shown. A view-held state would be lost on navigation. *Alternative*: state in `QmtApp` like `invite_form`: rejected for those two reasons.

```mermaid
stateDiagram-v2
    [*] --> Editing: open_join(text?)
    Editing --> Editing: text changed (inspect)
    Editing --> ConfirmRestart: Join, mesh off, sessions open
    Editing --> Restarting: Join, mesh off, no sessions
    ConfirmRestart --> Restarting: confirm
    ConfirmRestart --> Editing: cancel
    Restarting --> Connecting: agent reconnected with mesh
    Restarting --> Failed: restart failed
    Editing --> Connecting: Join, mesh on
    Connecting --> Joined: mesh/join ok
    Connecting --> Failed: error or 45 s
    Failed --> Connecting: Try again
    Joined --> [*]: dismiss / next step
```

### D2. Join from "mesh off" reuses the mesh switch, then continues

`set_mesh_enabled` already restarts the bundled agent. `JoinFlow::Restarting` calls it and, when `mesh_restart_done` reports the new connection, issues `_querymt/mesh/join`. The restart confirmation is the existing `MeshConfirm` data shown inside the Join dialog (not a second dialog stacked on it, per the overlay guidance). *Alternative*: `qmtcode --mesh-join=…` on the command line: rejected, it writes a one-time token into the saved command line, which then fails (already consumed) on the next start, and it bypasses the progress states.

### D3. Preview is an agent method, with a graceful fallback

`querymt/mesh/inspectInvite` reuses `SignedInviteGrant::decode` + `verify` and `MeshRuntimeHandle::joined_iroh_scopes`/the mesh state store for `already_joined`. It is read-only and works with mesh off (the state store is opened without the swarm). When the method is not advertised, the dialog accepts any link with prefix `qmt://mesh/join/` or a bare token ≥ 40 URL-safe base64 characters and joins blind. The preview is requested after 300 ms of no typing, and only for a link that passes that cheap shape check, so pasting does not send a request per keystroke.

*Alternative considered*: decode in the app (it has `base64`). Rejected earlier with the user: it duplicates the binary wire format and signature rules in a second crate.

### D4. Join errors carry a `reason`

`control/mesh.rs` `join` maps the `anyhow` chain from `join_mesh_invite` to `reason` using the typed `InviteError` where one exists (`InviteRevoked`, `InviteConsumed`, `Expired`) and the dial failure from `admit_via_invite_on_runtime` for `inviter_unreachable`; anything else is `other`. The app switches on `reason` and falls back to the message, so an older agent (message only) still shows an error with `Try again`. The 45 s timeout is client-side (a `Timer` in the store flow) because the agent's own dial timeout is not specified here.

### D5. Machines list is a view over data the store already has

Rows come from the existing `access::peer_ids(rt)` + `rt.mesh_nodes` + `rt.sharing` (`mesh_sharing.rs render_sharing_nodes`). `peer_row` loses its inline editor and the include `Switch`; it keeps the name, online chip, active count and the two-direction summary, and opens the dialog. For agents without mesh access v1 (`!mesh_access_supported`) the sheet shows only the include switch and the "can't choose what each peer may use" note, replacing the old no-sharing card; the dialog keeps its fixed size (D6) there too, so most of it stays empty (DEV-9).

### D6. Machine dialog: reuse the sharing panel body

`sharing_panel` (outgoing editor, incoming view, stale and retry rows) becomes the dialog body with no logic change. The dialog is a centered modal built like the other dialogs (`modal_scrim` + `centered`), 600 px wide and a fixed 640 px tall (capped to the window) with a scrolling body, so choosing Custom, which adds controls, does not grow or re-centre the card. It has no animation. It is owned by `SharingPage.open` (the peer id); `editor_open` / `close_editor` (Escape handling) are extended so Escape closes in order: models dialog, quota editor, machine dialog. `sharing.sync` keeps working because it runs from `render_sharing_nodes`, which still runs whenever the page is drawn. The dialog's `Show their sessions` switch writes `set_remote_session_peer`.

*Alternatives*: a right-hand side sheet (built first and filmed, then replaced at the user's request: it squeezed the page and its content changed width); a sub-page (loses the list while editing and needs back navigation state).

### D7. Invite dialog and "mesh name = hostname"

`create_invite` passes `mesh_name = Some(hostname)` (currently `None`) and `uses = 1`; the existing TTL strings (`1h`, `24h`, `168h`) are kept. The dialog shows `last_invite` after creation using the existing `kit::qr_code`, `copy_button` / `flash_copied`. A pending-invite row re-opens the dialog from the invite's stored link; since `querymt/mesh/listInvites` does not return the token, only an invite created in this app run can be shown again, and older rows offer revoke only. This limit is stated in the row's detail ("Link shown only when created").

*Alternative*: add a `url` field to `listInvites`. Rejected: tokens at rest in a list reply widen what any ACP client sees, and the specs do not need it.

### D8. Leave mesh needs a mesh id the app can name

`querymt/mesh/status` already returns `scopes: [{kind, id}]` (`MeshScopeInfo`). The status line shows joined scopes (`kind == "iroh"`); `Leave mesh` is a menu on each. The agent method calls `leave_iroh_scope`, persists via `mark_left`, and announces it to every client with `querymt/mesh/left` `{ peer_id, mesh_id }`, the counterpart of `querymt/mesh/joined` (DEV-20). A hosted mesh has no Leave command: hosted meshes (created by the first invite) are active `iroh` scopes too, so each `scopes` entry carries an optional `role` (`member`, `host`, `both`, from the mesh state store; additive) and the app lists only `member` scopes, or every `iroh` scope when an older agent sends no role (DEV-17). The agent keeps the invite's mesh name with the membership and reports it as the scope's optional `name`, so the app names a joined mesh by that name, else the shortened mesh id, across app restarts too (DEV-21); one row per joined mesh under the status line holds the `Leave mesh` menu (DEV-2, DEV-5). Leaving waits for the mesh runtime to drop the mesh's routes and close connections to peers nothing else keeps, withdraws this node's records under the mesh, and the node listing skips unreachable peers known only through left meshes (DEV-18). Machines with saved sharing are listed as offline peers, so the confirmation can also forget their sharing (`forget_peers`, `features.mesh_leave_forget`; DEV-19).

### D9. `qmt://` links: OS registration, then the existing instance socket

- **Registration**: macOS `CFBundleURLTypes` in `scripts/package/macos.sh`'s Info.plist; Linux `MimeType=x-scheme-handler/qmt;` and `%U` in `packaging/linux/querymt-gpui.desktop`, which `scripts/package/linux.sh` copies and checks for that line (DEV-4); Windows `HKCU\Software\Classes\qmt` keys in `packaging/windows/installer.nsi`.
- **Delivery**: `Command` in `quick/instance.rs` gains `Join(String)` (wire: `join <url>`). The instance socket listens whenever the app runs (not only with the quick panel enabled), so a link reaches the running app either way; a plain second launch without a link behaves as before (DEV-3). A second launch with a URL argument calls `forward`; the first instance sends a `Signal::Join` to the app, which calls `store.open_join`. macOS delivers URLs to the running process through the application delegate rather than argv: GPUI's `on_open_urls` is used there and feeds the same `open_join`. With no instance running, the URL argument (or the first `on_open_urls` call) is held and applied once the window exists.
- **CLI**: `CliArgs` accepts one optional positional `qmt://…` argument.
- **Privacy**: logs print only `qmt://mesh/join/…` without the token.

*Alternative*: a separate small handler binary. Rejected: duplicate packaging and no access to the running app.

### D10. Palette entries

Added in `ui/keys.rs` beside the existing page entries; `Invite machine…` is built only when the primary agent has `features.mesh`. Both call the same store methods as the page buttons.

### D11. Filmability

All new controls get `test_support` ids behind `#[cfg(test)]` (see the demo skill's `making-filmable.md`). The harness gains: `world.clipboard` (text placed on the fake clipboard before frame 0), `[world.mesh.invite]` (the invite a link opens: `mesh_name`, `inviter`, `expires_in`, `join_delay`, `join_error`; with it the scene's `nodes` are reported only after the join), `[[world.mesh.invites]]` (invites the agent lists as usable), `world.mesh.created_url` (the link `createInvite` answers with), `[world.mesh.share]` (the scripted agent offers mesh access, with these providers and models to share), and a scripted `leave` answer. A scripted `join_error` is a message only (the harness reply has no error data), so the app reads it by its words like an older agent; the `reason` path is covered by store tests (DEV-7). Production code is unchanged: all of it is test-only or reached through the app's real handlers.

## Risks / Trade-offs

- **[A link arrives while the agent restarts]** → `JoinFlow` is in the store and queues the link as `pending_link`; the dialog offers it after the current flow ends (matches the spec scenarios).
- **[Join blocks on a relay-only inviter]** → 45 s client timeout with `Try again`; the join itself is idempotent (`already_joined`), so a retry after a timeout that actually succeeded is harmless.
- **[macOS URL delivery differs from argv]** → both paths end in `open_join`; the delivery code is thin and the shared part is unit tested. Real OS registration is verified manually on each platform (see tasks).
- **[Moving the editor into a dialog breaks Escape/focus order]** → extend `editor_open`/`close_editor` and add tests for the layered Escape scenario before moving the rows.
- **[Invite link cannot be re-shown for old invites]** → stated in the row; the alternative widens token exposure.
- **[Agents without `inspectInvite`/`leave`]** → capability-gated; blind join and hidden Leave are specified.
- **[Install-time scheme hijack]** → registration is per user, for `qmt` only, and the app never acts on a link without a click on `Join`.

## Migration Plan

No data migration. Rollout order: agent methods and capability flags first (additive, old clients ignore them), then the app (which tolerates agents without them), then installers. Rollback is per component: removing the app change restores the old page; the agent methods are inert without a client.

## Open Questions

- Whether to also register `qmt://` for the portable/AppImage install (the AppImage cannot register itself without a desktop integration prompt). Does not change the specs or tasks; treated as follow-up.
