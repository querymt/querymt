# Spec Delta

## Purpose

Defines how QueryMT Desktop presents a mesh to its user: starting or joining one, seeing which machines are in it, inviting a machine, and choosing what each machine may use. The page is organised around those tasks rather than around the agent's counters.

## ADDED Requirements

### Requirement: Mesh off offers to start or join
When the selected agent runs without mesh, the Mesh page SHALL show two equal choices, `Start a mesh` and `Join a mesh`, and SHALL NOT show counters, a machines list or invites. For the bundled agent each choice turns mesh on, asks for confirmation first when sessions of that agent are open, and restarts the agent. For an agent whose command line is the user's own, the page SHALL say that mesh is set there and offer neither choice.

#### Scenario: Start a mesh with no open sessions
- **GIVEN** the bundled agent runs without mesh and no session of it is open
- **WHEN** the user chooses `Start a mesh`
- **THEN** the agent restarts with mesh on, the page shows "Turning mesh on…" while it restarts, and then shows the mesh-on page

#### Scenario: Join a mesh from the off state
- **GIVEN** the bundled agent runs without mesh
- **WHEN** the user chooses `Join a mesh`
- **THEN** the Join dialog opens, and mesh is not turned on until the user confirms joining a previewed or pasted link

#### Scenario: Agent with its own mesh setting
- **GIVEN** the agent's command line is not the plain bundled form
- **WHEN** the Mesh page is shown with mesh off
- **THEN** the page says mesh is set in the agent's command line and shows no `Start a mesh` or `Join a mesh` choice

### Requirement: Mesh on shows machines first
With mesh on, the Mesh page SHALL show, in order: a one-line status naming this machine and whether it is online, the actions `Invite machine` and `Join with invite`, a `Machines` list, and `Pending invites` only when at least one invite can still be used. It SHALL NOT show summary counters.

#### Scenario: No peers yet
- **GIVEN** an agent with mesh on and no peers
- **WHEN** the Mesh page is shown
- **THEN** the Machines area says no machine has joined yet and offers `Invite machine` and `Join with invite`

### Requirement: Machine rows
Each machine row SHALL show the machine's name, whether it is online (an offline machine is marked, not hidden), its active session count when above zero, and a one-line summary of what it may use here and what this machine may use there.

#### Scenario: Peers and no invites
- **GIVEN** an agent with mesh on, peers `thor` (2 active sessions) and `odin-gpu` (offline), and no usable invites
- **WHEN** the Mesh page is shown
- **THEN** the page lists `thor` with "2 active" and `odin-gpu` marked offline, shows both invite actions, and shows no `Pending invites` section

### Requirement: Connection details on request
The peer ID, host name, transport, known-peer count and relay health SHALL be available from a `Connection details` control next to the status line, and SHALL NOT occupy the page otherwise. Each relay SHALL show whether it is reachable by text, not by colour alone. The peer ID SHALL be copyable.

#### Scenario: Open connection details
- **GIVEN** an agent with mesh on, a relay that is reachable and a relay that is not
- **WHEN** the user opens `Connection details`
- **THEN** it shows the peer ID with a copy action, the transport, the known-peer count, and each relay labelled "reachable" or "unreachable"

### Requirement: Machine dialog
Selecting a machine row SHALL open a centered modal dialog for that machine, over a dimmed page, and SHALL NOT expand the row. The dialog SHALL contain what the machine may use on this machine, what this machine may use there, and a `Show their sessions` switch, and SHALL carry the sharing editing the page offered before (modes, capabilities, providers, models, limits) with unchanged behaviour.

#### Scenario: Open and close a machine
- **WHEN** the user selects the row of `thor` and then presses `Escape`
- **THEN** a dialog titled `thor` opens over the page without animation, the list keeps its rows, the dialog closes, and focus returns to the `thor` row

#### Scenario: Switch sessions from the dialog
- **GIVEN** the global `Show remote sessions` switch is on and the `thor` dialog is open
- **WHEN** the user turns on `Show their sessions`
- **THEN** sessions of `thor` appear in the session list, as the per-peer include setting did before

### Requirement: Machine dialog is still and steady
The machine dialog SHALL appear and disappear at once, without a slide or other motion, and SHALL keep its size while its content changes, scrolling inside when the content is taller.

#### Scenario: Choosing Custom does not move the dialog
- **GIVEN** the `thor` dialog open with `No access` chosen
- **WHEN** the user chooses `Custom`, which adds tool and model controls
- **THEN** the dialog keeps its position and size and its body scrolls if the new controls do not fit

### Requirement: Closing the dialog keeps unsaved edits
`Escape`, the close control and a click outside the dialog SHALL close it and return focus to the selected row. While a sharing edit is unsaved, closing the dialog SHALL keep the draft and the row SHALL say it has unsaved changes.

#### Scenario: Unsaved sharing draft survives closing
- **GIVEN** the `thor` dialog with an edited, unsaved grant
- **WHEN** the user closes the dialog
- **THEN** the draft is kept, the `thor` row says it has unsaved changes, and reopening the dialog shows the draft

### Requirement: Show remote sessions stays a page setting
The page SHALL keep the `Show remote sessions` switch for listing other machines' sessions. While it is off, each machine's `Show their sessions` switch SHALL be disabled with the reason "Turn on Show remote sessions first".

#### Scenario: Global switch off
- **GIVEN** `Show remote sessions` is off
- **WHEN** the user opens a machine dialog
- **THEN** `Show their sessions` is disabled and states why

### Requirement: Invite dialog
`Invite machine` SHALL open a dialog with an expiry choice (1 hour, 24 hours, 7 days; default 24 hours) and a `Create invite` command. The invite SHALL be single-use and SHALL carry this machine's host name as the mesh name. While the request runs, `Create invite` SHALL be disabled and the dialog SHALL keep its choices. A failed request SHALL show the agent's reason in the dialog and keep the choices.

#### Scenario: Create and copy
- **GIVEN** a mesh-on agent whose host name is `studio.local`
- **WHEN** the user opens `Invite machine`, keeps the defaults and presses `Create invite`
- **THEN** the agent receives `querymt/mesh/createInvite` with a 24-hour lifetime, one use and mesh name `studio.local`, and the dialog shows the returned link, its QR code and `Copy link`

#### Scenario: Creation fails
- **GIVEN** an agent that rejects `querymt/mesh/createInvite`
- **WHEN** the user presses `Create invite`
- **THEN** the dialog shows the reason, keeps the chosen expiry, and `Create invite` is enabled again

### Requirement: Created invite is shown with its link and QR code
After creation the Invite dialog SHALL show the invite link, a visible QR code, and `Copy link`. Copying SHALL confirm with visible feedback.

#### Scenario: Copy feedback
- **GIVEN** the dialog showing a created link
- **WHEN** the user presses `Copy link`
- **THEN** the link is on the clipboard and the control reads "Copied"

### Requirement: Pending invites
`Pending invites` SHALL list only invites that can still be used. A row SHALL show the mesh name, the time left in words, and the uses left when limited, and SHALL NOT show the invite ID or the agent's status word. Revoking SHALL be a row command that asks for confirmation naming the invite, and the row SHALL show a busy state until the agent answers. A newly created invite SHALL be reachable from its row so its link and QR code can be shown again while it is usable.

#### Scenario: Revoke after confirming
- **GIVEN** a usable invite named `studio.local` expiring in 5 hours
- **WHEN** the user revokes it and confirms `Revoke "studio.local" invite`
- **THEN** the agent receives `querymt/mesh/revokeInvite` for it, the row shows a busy state, and the row disappears once the agent no longer lists it

#### Scenario: Used and expired invites are not listed
- **GIVEN** the agent lists one consumed invite, one revoked invite and one usable invite
- **WHEN** the page is shown
- **THEN** only the usable invite appears

### Requirement: Join dialog accepts a link and previews it
The Join dialog SHALL have one field for an invite link. When the clipboard holds a `qmt://mesh/join/…` link on opening, the field SHALL be pre-filled; the app SHALL NOT join without the user pressing `Join`. When the link is complete, the dialog SHALL ask the agent for a preview and show the mesh name, the inviting machine and the time left in words, and SHALL say how this machine will appear ("Members will see this machine as <host name>").

#### Scenario: Clipboard link is offered, not used
- **GIVEN** the clipboard holds a valid invite link
- **WHEN** the user opens the Join dialog
- **THEN** the field holds the link, the preview shows its mesh name, inviter and expiry, and no join request has been sent

### Requirement: Join dialog reports links that cannot be joined
A link that is not an invite, is expired, or is already joined SHALL be reported next to the field and SHALL keep `Join` disabled, except that an already-joined mesh SHALL offer to open the Mesh page instead. An agent without preview SHALL NOT block a link that parses as an invite.

#### Scenario: Not an invite
- **WHEN** the user pastes `https://example.com`
- **THEN** the dialog says this is not a QueryMT invite link and `Join` is disabled

#### Scenario: Expired invite
- **GIVEN** a link whose preview reports it expired
- **WHEN** the preview is shown
- **THEN** the dialog says the invite expired and asks the user to request a new one from the inviter, and `Join` is disabled

#### Scenario: Already joined
- **GIVEN** a link whose preview reports it is already joined
- **WHEN** the preview is shown
- **THEN** the dialog says this machine is already in that mesh and offers `Show mesh` instead of `Join`

#### Scenario: Agent without preview
- **GIVEN** an agent that does not advertise `querymt/mesh/inspectInvite`
- **WHEN** the user pastes a link that parses as an invite
- **THEN** the dialog shows the link as accepted without mesh details, and `Join` is enabled

### Requirement: Joining shows its steps and ends with a next step
Pressing `Join` SHALL send `querymt/mesh/join` with the link and show the dialog's steps: turning mesh on (only when the bundled agent first has to restart with mesh), connecting to the inviter by name, and joined. The dialog SHALL stay open until the outcome is known, and `Join` SHALL NOT be pressable twice.

#### Scenario: Join with mesh already on
- **GIVEN** a mesh-on agent and a previewed link to mesh `studio` from `studio.local`
- **WHEN** the user presses `Join`
- **THEN** the dialog shows "Connecting to studio.local…", then "Joined studio", and offers `Show their sessions` and `Choose what they can use`

#### Scenario: Join from the off state
- **GIVEN** the bundled agent runs without mesh and no session of it is open
- **WHEN** the user presses `Join` on a valid link
- **THEN** the dialog shows "Turning mesh on…" while the agent restarts, then "Connecting to studio.local…", then "Joined studio"

#### Scenario: Confirmation with open sessions
- **GIVEN** the bundled agent runs without mesh and two of its sessions are open
- **WHEN** the user presses `Join`
- **THEN** the dialog first asks to restart the agent and names the two sessions that lose their live connection, and nothing restarts until the user confirms

### Requirement: A completed join offers next steps
On success the dialog SHALL name the mesh and the inviter and offer `Show their sessions` and `Choose what they can use`; both SHALL take the user to the Mesh page with the inviter's sheet open. When the joined mesh's peers arrive, the Machines list SHALL show them without a manual refresh.

#### Scenario: Next step opens the inviter
- **GIVEN** a completed join
- **WHEN** the user presses `Choose what they can use`
- **THEN** the Mesh page is shown with the dialog of the inviting machine open

#### Scenario: Peers appear after the join
- **GIVEN** a completed join and an agent that then reports two peers
- **WHEN** the agent sends `querymt/mesh/joined`
- **THEN** the Machines list shows those two peers without the user refreshing

### Requirement: A failed join keeps the link
When joining fails, the dialog SHALL keep the link, say what happened in plain words, and offer `Try again`. It SHALL distinguish: the inviter cannot be reached, the invite was revoked or used up, the invite expired, and any other reason, for which it SHALL show the agent's message. A restart that fails SHALL show the agent's failure with the existing `Start without mesh` and `Try again` choices.

#### Scenario: Inviter offline
- **GIVEN** an agent whose `querymt/mesh/join` fails because the inviter cannot be reached
- **WHEN** the user presses `Join`
- **THEN** the dialog says studio.local could not be reached and asks the user to check that it is online, keeps the link, and offers `Try again`

#### Scenario: Invite no longer valid
- **GIVEN** an agent whose `querymt/mesh/join` fails because the invite was revoked or consumed
- **WHEN** the user presses `Join`
- **THEN** the dialog says the invite is no longer valid and asks for a new one, and `Try again` is not offered

#### Scenario: Join takes too long
- **GIVEN** an agent that does not answer `querymt/mesh/join` within 45 seconds
- **WHEN** the time passes
- **THEN** the dialog says studio.local did not answer, keeps the link, and offers `Try again`

### Requirement: Leave mesh
A mesh the user joined SHALL be listed in the status area, and the page SHALL offer `Leave mesh` for it in a menu only when the agent advertises `querymt/mesh/leave`. Leaving SHALL ask for confirmation naming the mesh and what changes, then send `querymt/mesh/leave`. On success the page SHALL re-read the mesh; on failure it SHALL show the reason and keep the mesh.

#### Scenario: Leave after confirming
- **GIVEN** a joined mesh `studio` and an agent that advertises `querymt/mesh/leave`
- **WHEN** the user chooses `Leave mesh` and confirms `Leave "studio"`
- **THEN** the agent receives `querymt/mesh/leave` for that mesh, and the Machines list no longer shows as available its machines that have no route left; a machine still reachable through another joined mesh (or the LAN) stays available, and a machine with saved sharing and no route stays as an offline row (its sharing is not removed)

#### Scenario: The confirmation follows the forget choice
- **GIVEN** the Leave confirmation for `studio`
- **WHEN** it is shown without the forget choice selected, and then with it selected
- **THEN** both say that machines only in `studio` are no longer shown as available and their sessions leave Sessions; the first says machines with saved sharing stay as offline rows, the second that machines whose sharing is forgotten are removed

#### Scenario: Older agent
- **GIVEN** an agent that does not advertise `querymt/mesh/leave`
- **WHEN** the Mesh page is shown
- **THEN** no `Leave mesh` command is offered

### Requirement: Leave can forget sharing
When the agent advertises `features.mesh_leave_forget`, the Leave confirmation SHALL offer an unticked "Forget sharing for machines only in this mesh". Ticked, the request SHALL ask the agent to forget them, and the machines it names SHALL leave the Machines list at once instead of staying as offline rows.

#### Scenario: Leave and forget sharing
- **GIVEN** a joined mesh `studio`, an agent that advertises `features.mesh_leave_forget`, and a machine of `studio` with saved sharing
- **WHEN** the user ticks "Forget sharing for machines only in this mesh" and confirms `Leave "studio"`
- **THEN** the agent receives `querymt/mesh/leave` with `forget_peers: true`, and the machines it reports as forgotten no longer appear, not even as offline

#### Scenario: Forgetting that failed is reported
- **GIVEN** a leave of `studio` with forgetting whose reply names machines in `failed_peers`
- **WHEN** the reply comes
- **THEN** the page says their sharing could not be forgotten and that the agent tries again when it restarts, and offers no retry of its own; those machines stay listed, as offline when no route reaches them and as available when one still does (a LAN route)

#### Scenario: Agent that cannot forget
- **GIVEN** an agent that advertises `querymt/mesh/leave` but not `features.mesh_leave_forget`
- **WHEN** the Leave confirmation is shown
- **THEN** it offers no forget option and the request carries no `forget_peers`

### Requirement: Palette entries
The command palette SHALL offer `Join mesh…` and `Invite machine…`. `Join mesh…` SHALL open the Join dialog from any page. `Invite machine…` SHALL open the Invite dialog and SHALL be offered only when the agent runs with mesh.

#### Scenario: Join from the palette
- **GIVEN** the user is on the Sessions page
- **WHEN** the user runs `Join mesh…`
- **THEN** the Join dialog opens over the current page

#### Scenario: Invite entry hidden with mesh off
- **GIVEN** the agent runs without mesh
- **WHEN** the user lists palette entries
- **THEN** `Invite machine…` is not offered

### Requirement: Keyboard access and dismissal
Every command of the page and its dialogs SHALL be reachable by keyboard. `Escape` SHALL close the topmost of: a confirmation, a dialog, the machine dialog, and return focus to the control that opened it. In the Join dialog `Enter` SHALL press `Join` when it is enabled. Status SHALL never be shown by colour alone.

#### Scenario: Escape closes the top layer only
- **GIVEN** the machine dialog open and a revoke confirmation above it
- **WHEN** the user presses `Escape`
- **THEN** only the confirmation closes and the dialog stays open

#### Scenario: Enter joins
- **GIVEN** the Join dialog with a valid previewed link
- **WHEN** the user presses `Enter`
- **THEN** the join starts exactly as if `Join` had been pressed
