---
id: gpui-mcp-servers
title: MCP servers: saved servers, secrets, attaching to sessions and the tool inventory
description: How the desktop app keeps the user's MCP servers (state.json plus the OS credential store), offers the agent's OAuth connectors next to them, sends them with session/new, session/load and session/resume, attaches and detaches them on an open session through one state machine, shows their state on the composer's MCP servers button and in the servers dialog, and reads the session's tool inventory for the tools dialog.
tags: mcp, mcp servers, connectors, oauth, secrets, keyring, keychain, credential store, attach, detach, mcpServers, session/resume, chips, plus menu, mcp servers dialog, tools, tool inventory, tools dialog, toolsChanged, skipped servers, left out, show tools
knowledge_paths: ["crates/querymt-gpui/src/store/mcp_*.rs", "crates/querymt-gpui/src/ui/mcp_*.rs", "crates/querymt-gpui/src/ui/session_tools.rs", "crates/querymt-gpui/src/ui/connectors.rs"]
knowledge_sources: ["crates/querymt-gpui/src/store/mcp_servers.rs", "crates/querymt-gpui/src/store/mcp_secrets.rs", "crates/querymt-gpui/src/store/mcp_session.rs", "crates/querymt-gpui/src/store/mcp_tools.rs", "crates/querymt-gpui/src/store/mcp_notice.rs", "crates/querymt-gpui/src/ui/mcp_composer.rs"]
---

# MCP servers

The user keeps their own MCP servers in the app and attaches them to sessions; the agent
starts or reaches them (ACP `mcpServers`). Design: OpenSpec change
`openspec/changes/attach-session-mcp-servers` (**D9** secrets in the credential store,
**D10** the attach flow and snapshots, **D13** connectors in the same list, **D14** attached
servers are not hidden by the agent's tool allow-list); its delta specs
`desktop-mcp-servers` and `desktop-session-tools`. Module docs cite "design Dn" of that change.

## Saved servers and their secrets

- `SavedMcpServer { id, name, transport }` (`src/store/mcp_servers.rs`), with
  `SavedTransport::{Stdio { command, .. }, Http { .. }}`. `state.json` holds only the id,
  name, transport, command, the URL's host and the *names* of environment variables and
  headers (`Persisted.mcp_servers`; see [agent-connection.md](agent-connection.md),
  Persistence).
- Everything else (URL, arguments, variable and header values) is an `McpSecret { url, args,
  env, headers }` in the OS credential store (`src/store/mcp_secrets.rs`): service
  `querymt-gpui`, account `mcp-server/<id>`, one JSON object per server, through
  `querymt-keyring-store` / `keyring-core`. Calls block (Keychain prompt, Secret Service over
  D-Bus), so the store runs them on the background executor; `McpSecrets` caches every value
  read or written, so the Keychain is asked once per server per run. `SecretError` is
  `Missing` or `Unavailable(reason)`.
- The browser build has no credential store: every call fails and the MCP items are hidden.
- `save_mcp_server(editing, McpForm)` validates (`validate` → `FormErrors` per field), writes
  the secret first, then the list, and reports the save only after `persist::flush_saves`
  (native, on the background executor) has put the list on disk: the command is in
  `state.json` and its arguments are in the credential store, so the two must agree. When the edit dialog could not read the stored secrets
  (`McpForm.secrets_unread`, set by `form_of` without a secret), `validate` refuses a blank
  variable or header value, so those are never replaced with nothing (a blank URL is refused
  anyway). Arguments are not protected: `state.json` does not record them, so the form opens
  without any and saving it stores none unless the user enters them again. Editing a server
  attached to open sessions re-sends their selection (`resend_after_edit`). `delete_mcp_server` removes the secret, then the entry and
  any launch selection of it. "Reset app data" (`forget_mcp_servers`, from
  `reset_app_data`) drops the list and deletes every secret in the background.
- Session lists hold server **ids** (`session_mcp`: agent → session → ids), so renaming keeps
  attachments.

## Connectors

The agent's OAuth MCP logins (`mcp:<server>` entries of its auth status) that carry
`mcp_url` are **connectors**, attachable under the id `connector:<server>` (`connector_id`,
`connector_name`; D13). They are sent as HTTP servers with
`_meta.querymt.auth.type = "oauth"` and no headers; the agent supplies the OAuth settings and
login, and the app keeps no secret. `mcp_choices(agent)` lists saved servers and connectors
together by name. `mcp_profiles` / `mcp_agent_config` tell which connectors the session's
profile already provides (`mcp_launch_profile_servers`, and after load the inventory's
`Origin::Agent` rows, `mcp_profile_servers`); the picker shows those as attached "from
profile".

## Sending servers: new, load, fork, resume

- `build_servers(attached, saved, connectors, secrets)` turns ids into ACP objects
  (`{ name, command, args, env }` or `{ type: "http", name, url, headers }`) and reports
  `BuiltServers { servers, unavailable, missing }`. It reads the credential store, so it
  always runs off the UI thread.
- **Launch** (`AgentsStore::launch` in `src/store/launch.rs`; `LaunchRequest` and
  `new_session_params` in `src/store/launch.rs`): the start page's checked ids (`launch.mcp`,
  read per agent by `launch_mcp`) go in `LaunchRequest.mcp`; `new_session_params(.., servers)`
  carries them. A session on a mesh peer gets none (`McpSnapshot.remote`). After `session/new` the
  checked list becomes the session's attached list, including servers that had to be left
  out (`attach_launched_mcp`). A new session is shown without a load, so the launch reads its
  tool inventory once (`request_tools`), which gives the servers' state.
- **Load**: an open session cannot read the store ([sessions.md](sessions.md), "Calls go one
  way"), so the store hands each `OpenSession` an `McpSnapshot { attached, saved, connectors,
  secrets, remote }` and keeps it current (`sync_mcp_snapshots`, after every change to the
  list or an attachment). `OpenSession::load` builds `mcpServers` from it in the background,
  reports unreadable secrets with `OpenSessionEvent::McpLeftOut`, and drops a load that a
  newer one superseded (`load_seq`).
- **Fork** (`src/store/fork.rs`): the fork gets its source's attached list
  (`copy_attached_mcp`); the `session/load` that opens it carries the servers.
- **Resume**: changing the servers of an open session is `session/resume` with
  `{ sessionId, cwd, mcpServers }` (`resume_params`), which replaces the client servers.
  Only agents with `features.session_mcp_replace` (`AgentRuntime::can_replace_session_mcp`)
  get attaching (the `+` menu's MCP section, the chips, the saved servers in Settings). The
  OAuth connectors in Settings, the skipped-server notice and "Show tools" do not depend on it.

## Attaching to an open session (`src/store/mcp_session.rs`)

One state machine per session (`McpLive.flows`), shared by the `+` menu, a chip's remove and
retry, an edited saved server, and the follow-up after `session/load`:

```text
Applied --selection changed, idle--> Sending
Applied --selection changed, turn--> Pending (waits for idle)
Pending --idle, inventory loading or its read failed--> Pending (the read's answer pumps again)
Pending --idle, would remove another client's servers--> Held (waits for the user)
Applied --the user's own change would remove another client's servers--> Held (also during a turn)
Held --Remove (confirm_held_mcp)--> Pending (sent when idle)
Held --Discard my change (drop_held_mcp)--> Applied (nothing sent)
Held --new selection--> Pending
Sending --before the request: turn started or a newer selection--> Pending
Sending --before the request: inventory loading or its read failed--> Pending (the read's answer pumps again)
Sending --before the request: idle, another client's servers--> Held
Sending --answer (ok or error) or connection lost--> Reconciling
Reconciling --newest inventory read--> Applied (attached = what the agent reports)
Reconciling --agent refused, inventory read failed--> Applied (the selection from before)
Reconciling --agent accepted, inventory read failed--> Reconciling (read again, 1 s doubling, 5 reads at most)
Reconciling --agent accepted, method unknown or 5 reads failed--> Applied (what was sent)
Reconciling --connection lost--> Reconciling (read again when the agent is back)
```

`Pending` and `Held` are not `Phase` variants: both are `Phase::Applied` with a `pending`
selection, and `Held` also has the `held` flag (the test-only `McpPhase` reports it as
`Pending`).

- The persisted attached list is the **applied** selection. `mcp_selection(key)` is what the
  user asked for: the pending list, else the list in flight, else the applied one.
- `set_session_mcp(key, selection, resend)` (for a change the user makes in the app through
  `request_session_mcp`, see below) stores the pending list and calls `pump_mcp`, which
  sends only when the flow is `Applied` and not held, the session is idle
  (`view.running()`), the agent is connected and `mcp_availability` is `Enabled`. One resume
  per session is in flight. A selection changed and changed back during a turn sends
  nothing.
- `send_mcp` builds the servers in the background, then asks `still_sendable` right before
  the request. The change goes back to waiting when a newer selection is pending (the newer
  one goes instead), when the session started a turn meanwhile (pending until idle), when
  the inventory is being read or its last read failed (pending; see the inventory gate
  below), or when it would now remove another client's servers the user did not approve
  (held).
- `pump_mcp` runs on a selection change, on `OpenSessionEvent::Idle` and `TurnFinished`
  (see [sessions.md](sessions.md)), after a load, and on reconnect (`continue_mcp_agent`
  from `rebind_sessions`). Nothing here sends `replayFrom`.
- `finish_send` records the response's skipped servers, keeps an agent error (`McpError`) for the
  servers button and dialog (`refused`, with the servers the change added and removed, so
  `mcp_failed_change` can make it once more), and moves to `Reconciling`; `reconcile_mcp` reads the tool inventory and
  reads again when a newer read started meanwhile (`Inventories::seq`), and
  `finish_reconcile` applies the newest answer: the attached list becomes what the agent
  reports (servers the app could not build stay attached), then it saves and re-syncs the
  snapshots. A failed read falls back to the selection from before only when the agent
  refused the change; after an accepted change it stays `Reconciling` and
  `retry_reconcile_later` reads again, `RECONCILE_READS_MAX` (5) reads at most, then settles
  on the sent list (the chips show "state unknown"). An agent without the inventory method,
  not listed (`ToolsError::Unavailable`) or answered with "Method not found"
  (`ToolsError::Unsupported`), counts the sent list as applied at once. A read lost to a
  dropped connection leaves the flow in `Reconciling` until the agent is back.
- The inventory gate (`inventory_gate`, used by `pump_mcp` and `still_sendable`): while the
  agent's tools can be read (`can_read_tools`), no resume goes out on an inventory that is
  being read (`Loading`), because it may not list servers another client attached meanwhile.
  The change stays pending and the read's answer pumps again (`request_tools` calls
  `pump_mcp` when its newest read ends), so the held-removal check runs against the answer. A
  failed read (`Failed`, not "Method not found") sends nothing either: the inventory is read
  once more (`Flow::rechecked`), and a second failure shows "Could not check which servers
  other apps added" on the servers button. A new selection or a chip's retry (both go through
  `set_session_mcp`) clears `rechecked`, so the inventory is read once more for it. An agent
  whose tools cannot be read, or that does not know the method (`ToolsState::Failed` with
  `unsupported`), has no inventory to wait for: the change goes out.
- `after_load_mcp`: starts the inventory read, and a session with attached servers re-sends
  them through `session/resume` (so a session that was already running on the agent uses
  them); the gate holds the re-send until the read answers. Without attached servers only the
  inventory is read.
  A session opened again while a change waits (for the turn or for the user) reads the
  inventory too, since `adopt` forgot the last answer; a change on its way reads it itself.
- Another client's servers: `mcp_elsewhere` lists client servers in the inventory that this
  app did not attach. They show as read-only chips. A change that would remove servers nobody
  approved is held: `hold_if_unapproved` sets `held`, the servers button and dialog show it,
  and `confirm_held_mcp` (approves only the servers it named) / `drop_held_mcp` send or drop
  it (`mcp_held` reads it, `mcp_held_change` what it would do). `pump_mcp` holds when the
  change would go out; `request_session_mcp` holds the user's own change at once.
- Availability (`mcp_availability`, `launch_mcp_availability`): `Hidden` on wasm or without
  `session_mcp_replace`; `Disabled(reason)` for a session on another node, a read-only
  session or a disconnected agent; else `Enabled`.

## Chips and notices

`mcp_chips(key)` yields one `McpChip { id, name, state }` per server of the selection, with
`ChipState`: `Pending`, `Connecting`, `Connected { tools }`, `LeftOut` (connected, but the
agent's tool settings leave every tool of it out), `Skipped { kind, error }` (the agent left it
out), `Disconnected`, `SecretsUnavailable` (not sent), `Missing` (its saved definition was
deleted, or the agent no longer lists the connector), `Elsewhere` (another client's,
read-only) and `Unconfirmed` (the inventory could not be read). `removable()` and
`retryable()` decide the controls; a secrets problem offers "Edit…" as well as "Retry".

Skipped servers (`src/store/mcp_notice.rs`): `_meta.querymt.skippedMcpServers` of
`session/new` / `load` / `resume` replaces the session's list, and
`querymt/session/mcpAuthRequired` adds to it; `SkippedKind` is `AuthRequired`,
`AuthUnavailable`, `ConnectFailed` or `UnsupportedRemote`. The transcript's MCP notice
(`src/ui/session_view/chrome.rs`) leaves out servers that already have a chip unless signing in can
help; a connector this app attached gets "Use in this session" after sign-in, which re-sends
the selection instead of asking for a new session.

## Tool inventory (`src/store/mcp_tools.rs`)

`querymt/session/tools` (sent as `_querymt/session/tools`, like every ACP extension method;
over stdio the agent answers the bare name with "Method not found") returns
`ToolInventory { tools, left_out, servers }`: each tool's
`ToolSource` (`Builtin`, `Provider`, `Mcp` with its server), tools left out with a
`LeftOutReason` (`Denied`, `Shadowed` by another source), and `InventoryServer` rows
(`Origin::Agent` or `Client`, `Status::{Connected, Skipped, Disconnected}`, tool count,
skip kind, error). One cached `ToolsState` (`Idle`, `Loading`, `Loaded`, `Failed { error,
unsupported }`) per session; `unsupported` is set for "Method not found", where asking again
cannot help, and is what lets the inventory gate let a change through.

- `request_tools` sends whenever `can_read_tools` allows (else it returns
  `ToolsError::Unavailable` without a request), even while a read runs; the newest read wins,
  and an older answer is returned to its caller without replacing the cache. `seq(key)` is
  the number of the newest read started, for a caller that must act on the newest answer.
  When the newest read ends (after the `again` follow-up is started) it calls `pump_mcp`, so a
  change waiting for the inventory goes on.
  Answers for a closed session are not cached; a session opened again reads anew (`adopt`
  forgets the old entry).
- `querymt/session/toolsChanged` is a hint (`on_tools_changed`, routed next to
  `mcpAuthRequired` in `on_incoming`): while a read runs it only sets `again`, so a burst
  costs one read in flight and one after it. A hint for a session that is not open only
  clears its cache entry.
- `offers_tools(key)`: the agent lists the method and the session is not hosted on another
  node. `can_read_tools` also requires a live connection.

## UI

- **Composer** (`src/ui/mcp_composer.rs`): `McpHost` (extends `AttachmentHost`) is
  implemented by `QmtApp` for the start page (`McpTarget::Launch(agent)`, the next session's
  selection) and by `SessionPane` (`McpTarget::Session(key)`). The `+` menu
  (`start::add_menu`) is "Attach files", then the MCP entries (`mcp_composer::entries`: the
  reason label when they are disabled, then one "MCP servers…" item, `McpEntry::Servers`,
  that opens the servers dialog); "Show tools" is only in the command palette. No server, saved or connector, is listed
  in the menu itself. The selection's state is not a chip row: `servers_button` is one button
  in the composer's toolbar (start page and session; in a compact pane, the one-line row) with
  the MCP mark (`kit::mcp_icon`), the count and `overall` (a warning dot on a problem, a
  spinner while connecting or waiting for the turn), the states in its tooltip; it opens the
  servers dialog, hidden while nothing is attached, failed or held. The last change's error
  (`mcp_error`: the agent refused it, or the inventory could not be checked) is a problem of
  the button, named in its tooltip, and so is a held change ("A change is waiting for your
  answer"), for which the button also says "Waiting for you" when the session's toolbar has
  room (`SessionPane::toolbar_room` measures it; never in a compact pane); neither is a line
  in the composer.
- **Servers dialog and form** (`src/ui/mcp_servers.rs`): "MCP servers…" opens
  `McpServerPicker` (title "MCP servers"). While a change is held it shows only that
  (`change_view`): what would be removed, added and stay, "Remove …" and "Discard my change",
  where the keyboard starts (`first_focus`; `keep_focus` moves it when what had it goes).
  Closing is no answer. `request_selection` opens it from other places (the sign-in notice, an
  edit in Settings) only to ask, and an answer closes it then (`only_asks`). Otherwise it is a
  search, a hint line (or the reason nothing can
  be changed), and every saved server and connector as a `kit::card_row`: MCP mark, name,
  summary and, on the right, an accent ✓ before the ⋮ when attached (or selected for the
  next session on the start page; muted for "from profile"; the empty slot keeps the checks
  in one column, as `profile_select.rs` does). The summary line adds,
  when attached, the server's state (`state_label`), and a server whose problem sending the
  list again can fix (`McpChip::retryable`) has a "Retry" before the ✓. The session's servers
  that are neither saved nor connectors are rows too (`chip_only_rows`): one another client
  attached (checked, locked) and a deleted saved server (checked; a click detaches it). A click, or Enter on the highlighted row
  (Up / Down; the highlight shows once the arrows are used or while searching), toggles it
  (`request_session_mcp`, so removing another client's servers still asks)
  and the dialog stays open (`on_ok` returns false); "from profile" rows are checked and
  locked (`PickerRow::locked`). A saved server has a vertical ⋮ menu (`server_menu`: Edit… opens
  `open_edit_dialog`, Delete… `confirm_delete`) on top of the dialog; connectors have none.
  The footer is "New server…" (the form on top, attaching what it saves) and "Done". With
  nothing saved the dialog opens anyway and says so (`mcp-picker-empty`). The list paints the
  dialog's background over its corners (`kit::corner_mask`) so tinted rows stay rounded. The
  form is a dialog entity with a Command / URL segmented choice, argument, variable and header
  rows, and per-field errors; its `Then` says whether a save also attaches to a session or
  checks the server for launch. Every dialog here fades (`kit::DIALOG_ENTRANCE`), none
  slides (see [ui.md](ui.md), "Dialogs and motion"). The last change's error replaces the hint
  line (`error_view`, "Did not work": the servers of the change, the reason from the error's
  `data`, "Try again", the raw error behind "Details", "Dismiss"); dismissing it or a later
  change clears it and the button. The buttons of the error and the question are app buttons
  the keyboard reaches (`key_button`: Enter is the dialog's own key otherwise).
- **Settings → Connectors** (`src/ui/connectors.rs`): one "MCP servers" list (D13) of the
  saved servers (Add, and the same ⋮ menu, `saved_server_rows`; only when the primary agent can attach) and the
  agent's OAuth connectors (sign in), connectors needing sign-in first, then by name. The tab
  shows when either applies.
- **Tools dialog** (`src/ui/session_tools.rs`, `open_tools_dialog`; a fading dialog, not a
  gpui-kit sheet, which always slides): `SessionTools` draws `AgentsStore::tools` as
  groups (built-in, provider, one per MCP server with its origin and count), a collapsed
  "Not available (n)" section of left-out tools with reasons, and a Retry on a failed read;
  it owns no inventory. Opened from the command palette's "Show tools" only
  (`PaletteTarget::ShowTools`, `src/ui/keys/palette.rs`), when `offered_for` allows.
- The quick panel launches its chats with no servers (`LaunchRequest.mcp` is empty); once a
  chat is open, its compact `SessionPane` has the same `+` menu and servers button.

## Logging

`src/rpc_log.rs` records requests with `mcpServers` redacted (`redact_mcp_servers`): only
`name`, `type` and `command` and the names of variables and headers are kept, so wire
recordings (Developer mode) never hold secrets. A failed load's copyable report names the
servers only.

## Testing

- Store flows (launch, load, fork, resume, reconcile, reconnect, edits, other clients):
  `src/store/open_tests.rs`, with the in-memory credential store from
  `mcp_secrets::testing::install_mock` (`install_locked` for an unreadable store). Held
  changes: `change_held_when_another_client_attached_meanwhile`,
  `resend_after_load_asks_before_removing_a_shared_server`,
  `keeping_the_shared_server_sends_nothing`; the inventory gate:
  `change_waits_for_an_inventory_read_in_flight`,
  `failed_inventory_read_does_not_resend_after_load` (a second failure shows "Could not check
  which servers…"); reconciling:
  `an_accepted_change_waits_for_a_readable_inventory`,
  `an_overtaken_read_does_not_settle_the_change`,
  `unknown_inventory_method_settles_on_what_was_sent`,
  `failing_inventory_reads_stop_after_five`. Tests match the wire name
  `_querymt/session/tools`, so a request without the `_` fails them.
- List, validation (`unread_secrets_are_not_replaced_with_blanks`) and `build_servers`:
  tests in `src/store/mcp_servers.rs`; skipped-server parsing in `mcp_notice.rs`.
- UI: tests in `src/ui/mcp_composer.rs` (menu, servers button, the dialog's error and question), `src/ui/mcp_servers.rs` (picker,
  form, the question from another place), `src/ui/session_tools.rs` (tools dialog), `src/ui/connectors.rs` (settings
  list) and `src/ui/keys/tests.rs` (`palette_offers_show_tools`). Agents in these tests report
  `features.session_mcp_replace` and list `querymt/session/tools` explicitly.
- Redaction: `mcp_server_secrets_are_not_recorded` in `src/rpc_log.rs`.

## Files

| File | Purpose |
|------|---------|
| `../src/store/mcp_servers.rs` | Saved servers, connectors, validation, building ACP `mcpServers`, `McpSnapshot`, launch selection. |
| `../src/store/mcp_secrets.rs` | Server secrets in the OS credential store, with an in-memory cache; test stores. |
| `../src/store/mcp_session.rs` | Attach state machine per open session, held changes, chips, availability, follow-up after load and reconnect. |
| `../src/store/mcp_tools.rs` | `querymt/session/tools` inventory cache and the `toolsChanged` hint. |
| `../src/store/mcp_notice.rs` | Servers a session had to skip, with the agent's `kind`. |
| `../src/ui/mcp_composer.rs` | `McpHost`, the `+` menu's "MCP servers…" item and the composer's servers button (findable by id, for film scenes and tests). |
| `../src/ui/mcp_servers.rs` | "MCP servers" dialog (attach / detach, ⋮ edit and delete; a row is a listbox option named by the server, so a scene or test finds it as `role:listboxoption label:<name>`), the question about a held change, the last error, add/edit form dialog, saved-server rows. |
| `../src/ui/session_tools.rs` | The session's tools dialog and where it is offered. |
| `../src/ui/connectors.rs` | Settings → Connectors: saved servers and OAuth connectors in one list. |

Related: [agent-connection.md](agent-connection.md) for the store and routing,
[sessions.md](sessions.md) for `OpenSession` and its events, [ui.md](ui.md) for the composer
and the palette.
