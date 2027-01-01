---
id: gpui-ui
title: UI shell, pages and the session pane
description: How the main window is put together (QmtApp, pages, sidebar, modals), how one SessionPane renders a session in both the main window and the quick panel (density, RenderCtx, row cache), and the shared pieces (model picker, keys, themes, palette, accents, typography and font settings, fuzzy search).
tags: ui, gpui, quote, quotes, quoting, text menu, selection, diff, diffs, turn diff, edit card, diffy, detached, reconnect, unreachable, navigation, history, back, forward, url, routes, deep link, f5, refresh, find, search in session, cmd-f, mermaid, diagrams, markdown, shell, pages, sidebar, session pane, composer, plus menu, transcript, rows, density, compact, render, model picker, keybindings, actions, theme, themes, palette, accent, appearance, typography, fonts, font size, code size, text settings, search
knowledge_paths: ["crates/querymt-gpui/src/ui/**", "crates/querymt-gpui/src/theme/**", "crates/querymt-gpui/src/search.rs", "crates/querymt-gpui/src/session/patch.rs"]
knowledge_sources: ["crates/querymt-gpui/src/ui/mod.rs", "crates/querymt-gpui/src/ui/session_pane.rs", "crates/querymt-gpui/src/ui/model_picker.rs", "crates/querymt-gpui/src/ui/keys.rs#bind_keys", "crates/querymt-gpui/src/theme/mod.rs", "crates/querymt-gpui/src/theme/fonts.rs", "crates/querymt-gpui/src/ui/text_settings.rs", "crates/querymt-gpui/src/ui/diff_view.rs"]
---

# UI shell, pages and the session pane

GPUI via `gpui-kit` (which re-exports gpui, gpui-base, gpui-component and Lucide icons at
matching versions). The design and coding rules for GPUI Kit apps are in the
`gpui-kit` and `gpui-kit-design-guides` skills under `.agents/skills/`.

## The shell

- `QmtApp` (`src/ui/mod.rs`) is the main window's root view. It holds
  `Entity<AgentsStore>`, the current `Page` (`Start`, `Inbox`, `Sessions`, `Automations`,
  `Agents`, `Mesh`, `Settings`, `Session`, `Setup`, `Workspaces`), page state, and the main
  `SessionPane`. It observes the store and re-renders on list-level changes.
- **Render cost.** No view is `.cached()`, so any notify of any view re-renders the whole
  window, sidebar and transcript included. Two rules follow:
  - Motion must not notify at the display rate. `kit::spinner` (and `loading_button`)
    turns its SVG with `Svg::with_timed_transformation`: painted once, moved in the scene
    without a render (`a_spinner_turns_without_rendering_its_view`). Only under reduced
    motion, where GPUI stops timed transformations, does it fall back to a 30 Hz clock (the
    indicator must still move). Motion that must be re-rendered asks for frames with
    `kit::request_frame_after(id, kit::ANIMATION_FRAME, ..)` (about 30 a second, one
    pending frame per id), not `window.request_animation_frame()`; the quick panel's session
    bars do. A ticking spinner clock once kept the window at 30 renders a second (30% CPU
    with a few thousand sessions listed).
  - Per-frame work must not grow with the catalog faster than one pass. Sorts compute
    each row's key once (`sidebar_sessions`, the palette's `session_rows`), lists clone only
    the rows shown (Start, the quick picker, Workspaces), and frame signatures use
    `util::FastHasher` / `FastMap` instead of SipHash. `note_render_rate` logs
    `busy app renders` (debug) once a second while the window renders more than 20 times a
    second (it compares the rate, not the count, since the window lasts as long as the app
    idled), which "slow app render" (one render over 16 ms) cannot see.
- `ui::open_main_window(store, cx)` starts opening the main window and returns a
  `Task<Result<(AnyWindowHandle, Entity<QmtApp>)>>` (windows open asynchronously since
  gpui-kit 1.0). Every caller awaits it: `open_at_startup` in `main.rs` at start (native:
  it activates the app and installs `QuickHost` only once the window exists; a refused window
  prints `startup_failure`, kills the local agents and exits 1; the web build spawns a task
  that panics on failure), and the quick panel's `QuickHost::with_main` when the main window
  is closed (see [quick-panel.md](quick-panel.md)).
- The window frame is GPUI Kit's; the app owns only its header (`src/ui/chrome.rs`). The
  header's brand mark uses the compact `brand/querymt-small.svg` glyph when it renders at
  32 physical pixels or less, otherwise the light or dark stencil.
- Navigation (`src/ui/nav.rs`): a `Route` (page, Sessions tab, Settings section, or a
  session's agent and id) and a back/forward `History`. Code keeps changing the page
  as before (`go`, `open_ref`, tabs). The initial desktop route (`nav::initial_route(cx)`)
  comes from `QMT_SESSION`, then `--page` (read from the `CliArgs` global that `main` sets)
  or its `QMT_PAGE` fallback. `QmtApp::sync_route`, called at the top of
  `render`, reads the route back and records it when it changed, so every way of getting
  somewhere is a history step. Setup and a session still starting are not recorded.
  Travel (`navigate`, `show_route`) marks the entry as restoring: the route it lands on
  replaces that entry instead of adding one. Deleted sessions leave the history.
  Desktop: Alt+Left/Right (Cmd+[ / ] on macOS), mouse back/forward, Backspace /
  Shift+Backspace outside text fields and overlays; F5 and Ctrl/Cmd+R run the page's
  refresh (`refresh_page`). Web: the route is the URL, the old web UI's paths (`/`,
  `/sessions?tab=archived`, `/settings?section=providers`, `/sessions/<agent>/<id>`);
  each step is `pushState`, browser travel arrives as `popstate` (entry ids in the
  state). Back/forward, Backspace and the mouse buttons walk the browser's history; F5
  and Alt+Left are left unbound for the browser. A session URL opens once its agent
  lists it (`pending_open`); `index.html` has `<base href="/">` so nested paths load
  the app, and the server must answer unknown paths with `index.html` (`qmtcode
  --dashboard` does; `miniserve --spa`).
- Pages are mostly one file each (`start.rs`, `sessions.rs`, `agents.rs`, `settings.rs`,
  `automations.rs`, `mesh.rs`, `workspaces.rs`, `setup.rs`, `inbox.rs`). Dialogs are the
  app's own centred modals. `src/ui/kit.rs` holds small shared presentational helpers.
- The sidebar, Sessions list and open-session header menus share one **Edit title** entry
  (`src/ui/session_titles.rs`) for local sessions whose connected agent advertises
  `querymt/session/setTitle`. The same centred editor opens without sliding, prefills the
  effective title as the agent sent it (as shown when it has line breaks, which no typed
  title can; empty if none), saves on Enter and offers **Reset to default**. Escape,
  Cancel, the close button and the backdrop dismiss it even while saving. The request keeps
  running without the editor; errors appear inline only if it is still open. Drafts never
  replace the displayed title. The row ends in a **Regenerate title** button that closes the
  menu and acts without a dialog; it is disabled while a title change is pending or the
  agent has no ready title service. `pending_mark` shows a spinner beside the old title on
  the sidebar rows, the Sessions list and the header; a failure or a kept manual title is
  reported in a notification.
- **Mesh page** (`ui/mesh.rs`, organised around machines, not counters; OpenSpec change
  `redesign-gpui-mesh-page`). *Mesh off*: two equal choices, `Start a mesh` (turns mesh on:
  rewrites the bundled agent's command line and restarts it, confirming first when sessions
  of that agent are open) and `Join a mesh` (opens the Join dialog; mesh stays off until a
  link is joined). Only the bundled copy with the plain command line the app writes itself
  gets the choices; for any other command line the page says mesh is set there. See
  [agent-connection.md](agent-connection.md#the-mesh-switch-of-the-bundled-agent). *Mesh on*,
  in order: a status card (this machine's host name, Online/Offline, the actions `Invite
  machine` and `Join with invite`, one row per joined mesh with a menu holding `Leave mesh`
  when the agent advertises `querymt/mesh/leave`, and a collapsible `Connection details`
  row: peer ID with copy, transport, known peers, each relay labelled "reachable" or
  "unreachable" in words); `Machines` (with the `Show remote sessions` switch; "No machine
  has joined yet" when empty); `Pending invites` only while some invite can still be used
  (a row: mesh name, uses, time left; revoke asks first and then shows a busy state;
  selecting a row created in this app run shows its link again). Dialogs are centred modals
  drawn by `QmtApp` and driven by the store: the Join dialog (`ui/mesh_join.rs`, a
  projection of `JoinFlow`), the Invite dialog (`ui/mesh_invite.rs`: expiry, `Create
  invite`, then link + QR + `Copy link`), the machine dialog (`ui/mesh_sharing/machines.rs
  render_machine_modal`: no animation, 760 wide and as tall as its content, at most 720 (or
  92% of a smaller window), past which the body scrolls between the fixed header and save bar;
  its top stays where a full-height dialog would start (`top_anchored`), so it grows downward,
  choosing Custom included, without moving): the sessions setting, "What X can use here", then
  "What X lets you use", one under the other. One row per setting, its name left and its
  control right (`setting_row`); the meaning of the chosen Access (`access_said`, the former
  texts) and Tools (`tools_said`, the texts of the former level bar) follows its name on the
  same line, dim, the machine's name in it in the accent (`titled_row`); each Access choice
  keeps its own tooltip, Tools is a menu of levels, and no level gets a warning colour, the
  shell included. Destructive actions (Stop sharing, for the peer and per provider, and
  dropping a provider gone from here) are `kit::quiet_danger_btn`: no fill, muted danger text,
  a faint danger wash on hover. Each shared provider is one line (models, limit used with a
  thin bar, `usage_meter`, `+N model limits`; its hover fill rounded like the card, as a clip is
  square) that opens to its controls (`open_providers`; always open when just added, its limit
  is being edited, or a chosen model is gone). A limit's usage is one line
  (`access::short_usage_line`: no unit, the reset relative), the full line with the date in its
  tooltip (`usage_text`). The peer's side (`incoming_view`) reads the same way, read-only:
  Access and Tools as values with the same subtitle, its providers as lines with meters and a
  line per model limit. The save bar is pinned under the scrolling body (`save_bar`)), and
  `MeshAction` confirmations (revoke, leave). Escape closes the top layer only
  (`close_topmost` order: Join, Invite, the mesh confirmations (`MeshUi::close_confirm`: restart
  and `MeshAction`), then on the Mesh page the models dialog, quota editor and machine dialog
  (`SharingPage::close_editor`)); closing a machine dialog keeps unsaved drafts and returns focus to its row.
  The palette has `Join mesh…` (any page) and `Invite machine…` (mesh on only).
- Test-only hooks for the film harness ([development.md](development.md)):
  `QmtApp::show_session_for_test` and `show_page_for_test` (opens a `Page` the way the
  sidebar does, through `go`). Every sidebar entry (`nav_item`) carries `.test_support()`
  and is found by its label as element id (`Mesh`, ...), which the film harness, the driver
  and the headless tests click; it is inert unless the `test-support` feature is on (the old
  `findable` wrapper is gone). Test windows open through `ui/test_window.rs` (`open`,
  `ready`): `gpui_kit::open_window` is asynchronous and takes a `'static` builder, so
  fixtures use `TestAppContext`'s synchronous windows with the same `base::Root` around
  the view.

### QmtApp sub-states

`QmtApp` keeps the shell (the store, `page`, `nav`, `smooth_scroll`, `app_focus` and
`preview_focus`, the shared `pane`, `inbox_cards` and `model_picker`, `preview`, `fork`,
`worktree`, `confirm_undo` (the session asked from and the turn), `copied`, the header-press flags, `last_escape`, `dismissed`,
`_subs`) and the page structs that existed before (`AutomationPage`, `DelegateDialog`,
`SetupState`, `WorkspacesPage`, `TextUi`, `LogView`, `SideUi`). The state of every other
page or popover is a plain struct held by value, in the module of its page (design D3 and
D4 of `finish-gpui-restructure`):

| Group (`QmtApp` field) | Module | Owns |
|---|---|---|
| `SessionsUi` (`sessions`) | `ui/sessions/state.rs` | search input, filters, open groups, the virtual list, group limits, child rows, the delete confirmation |
| `SettingsUi` (`settings`) | `ui/settings/state.rs` | open tab, menus and disclosures, provider key editor, profile templates, the quick-panel shortcut recorder (native) |
| `AgentsUi` (`agents`) | `ui/agents/state.rs` | the add/edit dialog (`AgentDialog`) and its three inputs, the open details sheet, the delete confirmation |
| `MeshUi` (`mesh`) | `ui/mesh/state.rs` | Invite and Join dialogs (`invite_*`, `join_input`), connection details, `SharingPage`, the restart confirmation (native) and `MeshAction` |
| `PaletteUi` (`palette_ui`) | `ui/keys/palette.rs` | the command list state, open flag, mode, row to highlight, the targets last drawn |
| `StartUi` (`start`) | `ui/start/state.rs` | workspace and prompt fields, options panel flag, attachments, launch progress and task, a pending open, the workspace field |
| `OptionSelect` (`start.select`) | `ui/profile_select.rs` | the open Profile or Target select, its search, cursor, scroll and menu bounds; `disabled` items (a target without sessions) are greyed, last, and skipped by mouse and keyboard |

Rules:

- A sub-state never takes `Context`. Its methods take `&self` or `&mut self` and return
  values (`has_overlay`, `close_overlays`, `step_cursor`); the `QmtApp` method calls it,
  then does the side effects (`cx.notify()`, store updates, focus). A constructor that
  creates handles takes `&mut Window` and `&mut App` (`SessionsUi::new`,
  `StartUi::new`); the subscriptions stay in `QmtApp::new`, which only composes the
  groups.
- `QmtApp::overlay_open` is the shell checks plus the `has_overlay()` of each group. Escape
  (`close_topmost`) keeps its own order, interleaved with the shell's dialogs, so a group
  offers the closing steps it has (`close_menus`, `close_confirm`) and not one combined call.
- New state of a page goes into its group, not onto `QmtApp`. Logic that touches no
  handle gets a plain `#[test]`; logic with an input or a focus handle uses
  `#[gpui_kit::test]` with a `TestAppContext` (a group builds from its handles in a
  private `with_*` constructor for that). In a test module import names explicitly: the
  gpui glob brings a `test` macro that shadows `#[test]`.
- The groups were made with the `gpui-restructure regroup` helper, since deleted; the plans
  are in `openspec/changes/archive/2026-12-13-finish-gpui-restructure/plans/` (see
  [development.md](development.md)).

## SessionPane: one session surface, two densities

`SessionPane` (`src/ui/session_pane.rs`) shows one session and owns everything a surface
remembers about it: the strong `Entity<OpenSession>` handle that keeps it open, the back
stack for delegated sessions and verified transcript references (`Vec<SessionRef>`), the
transcript list, expanded rows, the composer, attachments and the request-card drafts.
Two panes showing the same session share the `OpenSession` and nothing else.

The state that is not the pane's shell is in three plain groups in `session_pane.rs`, held
by value (design D3 and D5 of `finish-gpui-restructure`; like the `QmtApp` sub-states they
never take `Context`):

| Group (`SessionPane` field) | Owns | Logic on the group |
|---|---|---|
| `ComposerState` (`composer`) | the prompt input, its resting and maximum lines (`set_composer_bar`), attachments and their error, the options popover, the slash list cursor, scroll and dismissal, why a command was not sent (`blocked`), the connector sign-in input (`oauth_code`), the comment inputs of the pending quotes shown (`quote_comments`), which draft it shows (`shown_draft`) and the one of the chat not started yet (`next_chat`) | `on_edit`: an edit resets the slash cursor, dismissal and `blocked` |
| `ChromeState` (`chrome`) | the details panel, actions menu, plan, waiting list and quotes list flags, the usage ring's totals, pin and hover | `close_popover` (quotes list, waiting list, details, menu, first open one), `close_all` (details and menu) |
| `ItemsState` (`items`) | expanded rows (`expanded`), the copied marker, the find bar, the turn changes panel, the edit card viewers (`diff_cards`) | `retain_for_session`: the viewers belong to one session |

What stays on `SessionPane` itself: the store, `density`, `glass`, `palette` (the only
field no other module reads, so the only private one), `session`, `back`, `transcript`,
`smooth_scroll`, `dismissed`, `cards`, `reserved_w` and the subscriptions. The
`session_view/` modules, `find.rs`, `diff_view.rs`, `turn_diff.rs`, `delegates.rs` and the
other `ui/` modules read the others, so those are `pub(super)`; the quick panel reaches a
pane only through its methods.

- The header uses the view's nonempty title, otherwise falling back to the catalog. An
  explicit null shows "Untitled session" without falling back to a potentially stale
  catalog title.
- `Density::Comfortable` is the main window; `Density::Compact` is the quick panel
  (collapsed tool/reasoning rows, smaller output caps, hover actions, a one-line composer,
  no usage ring, details or options panel). Density changes defaults and limits; there is
  no separate row code and no trait over the host.
- The composer's line limits come from `Density::composer_lines()`, except that a host
  showing the input alone as a bar calls `set_composer_bar(bar, bar_max_lines, cx)`: one
  line at rest, growing to `bar_max_lines` (the quick panel sizes it to the room its window
  has, see `quick-panel.md`). Corner radii of the composer, user bubble and tool rows are
  `Density::composer_radius`, `bubble_radius` and `chip_radius`; Compact takes
  `HUD_SURFACE_RADIUS` (12) and `HUD_CONTROL_RADIUS` (8) so it stays concentric with the
  quick panel.
- Pending request cards (permission, elicitation) are the last rows of the transcript, one
  each, at their full height: they scroll with the text, and the list follows to a new one
  only while it follows the tail. `Transcript::sync_requests` keeps the rows after the items'
  rows (`first_request` is the first) and splices only what came or went, so the reader's
  place stays. The rows have no `Row` and no signature: the list lays out visible rows every
  frame, and `request_row` (`session_view/body.rs`) draws the card from the pane's
  `RequestCards`, which holds the inputs, so a row that is not drawn loses nothing. Each row
  has a focus handle (`splice_focusable`): the list keeps drawing the row that holds the
  keyboard, so typing goes on while it is out of view; without it the app takes the focus
  (`on_focus_lost`). A press on the card itself does not move the keyboard to the row, which
  goes with the answer; only the card's fields take it. What floats over the transcript's end
  (`halo_pill`, and the notices and the composer in `floating_bottom`) blocks the mouse except
  the wheel, so a click there never reaches a card's button below it. While one is pending the activity bar says "Input needed"; a click
  (`scroll_to_request`) shows the first one from its top.
- An elicitation card (not a permission card) has a "Copy question" button (`request-copy`,
  the kit's `Clipboard`) at the end of its header, answered or not. It copies
  `store::request_help::request_text`: `# title`, the detail (left out when it repeats the
  title), the URL of a URL-mode request, then per field
  `## label (one choice | several choices | yes or no | a number | typed text)` with
  `(required)`, its description (left out when it repeats the label or the request's detail,
  as the card does, so nothing reads twice), one `- option: description` item per option and
  "Typed answers are accepted." when custom answers are allowed. A permission has no such text,
  so no button.
- An elicitation card's buttons are Submit (Open flow for a URL request) and Decline, the one
  way to refuse; the app sends `cancel` only on its own (a stopped run, a duplicate delivery).
  A question card (source `builtin:question`: the `question` tool, skill approval) has no title:
  the question heads it. A question form of two or more questions is stepped
  (`PendingRequest::stepped`): one question at a time, its text as the header line, and a
  segmented progress bar (`step_bar`, the gaps of `ui::segment_bar`): a `STEP_BAR` (9 px) strip
  along the card's top edge, its full width, absolutely placed by `request_card`, which adds
  the strip's height to the card's top padding; the end sections are cut from fills as tall as
  the card's corners (`CARD_RADIUS`), so they follow its rounded top corners. One section per
  question (done, current, pending; a click shows that
  question, a tooltip names it). The buttons are Back (from the second question), Next or
  Submit on the last, and Decline; Enter in a typed answer does Next before the last. Submit
  with a question open shows the first such question and its error. The question on screen is
  `RequestCards::steps`, kept per card with the request's `received_ms`, so a re-delivery keeps
  it and a new request starts at the first question. Answered and offline cards stack every
  question under the request's message.
- A permission request for `accept_delegation_result` (`RequestKind::Permission::accept`,
  `session::accept::AcceptAsk`) is titled "Accept result" and shows, instead of the arguments'
  JSON, what it would merge (`accept_body` in `ui/inbox.rs`): the delegation's objective and
  delegate (from the open session's `SessionView::delegations`; the delegation id when the session
  is not open or does not know it), the short result commit, and the files from the agent's
  `_meta.querymt.acceptReview` (eight, then "… N more files"; "The result changes no files." for an
  empty review). Its buttons keep the agent's option ids and say what they do
  (`PendingRequest::actions`): "Accept", "Accept all in this session" (every later merge of the
  session then runs unasked), "Reject".
- What belongs to the app leaves as a `SessionPaneEvent` (`Leave`, `Fork`, `OpenImage`,
  `ConfirmUndo`, `Worktree`, `DebugEvents`, `Delegates`, `ModelPicker`, `NewSessionIn`,
  `ConnectorSettings`, `OpenInMain`), handled by `QmtApp` or `QuickPanel`. Opening a
  delegated child session or a verified transcript reference is handled by the pane and
  adds the source to its back stack; it does not emit an app event.
- `SessionPaneEvent::Fork { turn, message_id }` carries identities, not a row index:
  the turn action calls `SessionPane::request_fork_at(ix)`, which names the turn
  (`turn_key`) and its fork message (`fork_point`), and `QmtApp::request_fork` opens the
  dialog only if `SessionView::fork_target_of(turn, message_id)` still finds that target
  (a quick panel hand-off may be taken up after the transcript changed).
- A fork or undo confirmation belongs to the session it was asked from: `ForkDialog::key`
  and `QmtApp::confirm_undo` (`Option<(SessionKey, String)>`) hold that key, because a quick
  panel hand-off can show another session in the main window before the user confirms.
  `show_session` drops an undo confirmation and a fork dialog not yet creating when the
  session shown changes (a fork being created finishes on its own); `confirm_fork` forks
  from the dialog's key, and the undo runs only while the main window still shows its key.
  `ConfirmUndo` is ignored when no session is shown.

## Composer `+` menu and MCP servers button

Both composers (the Start page's, on `QmtApp`, and a `SessionPane`'s) share
`start::add_menu`, generic over `McpHost` (`src/ui/mcp_composer.rs`, which extends
`AttachmentHost`). The menu is read when it opens: "Attach files", then the MCP section
(a reason label when it is disabled, then one "MCP servers…" item that opens the servers
dialog; no server is listed in the menu itself). "Show tools" is not in the menu: it is in
the command palette only. Attached servers belong to the session, not the message, so they
are not drawn between the prompt and the attachments: `mcp_composer::servers_button` is one
toolbar button next to Options (the MCP mark, `kit::mcp_icon`, served by `AppAssets` at
`MCP_ICON_PATH`; the count; a warning dot on a problem, a spinner while one connects; each
server's state in the tooltip) that opens the servers dialog. A last change that failed and a
change that waits for the user's answer (held) are problems of the button too, also while
nothing is attached; the dialog says why, or asks. A compact pane puts it in its
one-line row after the mode name, so the quick panel's chats have it too. The Start page's target is
`McpTarget::Launch(agent)` (the next session's servers), a pane's is `McpTarget::Session`.
The section and the button are hidden on the web build and for agents without
`session_mcp_replace`. The transcript's MCP notice (`SessionPane::mcp_notice`, `session_view/chrome.rs`) skips servers that
already have a chip unless signing in can help, and offers "Use in this session" for a connector signed in to after it
was attached. Dialogs, the tools dialog and Settings → Connectors are in
[mcp-servers.md](mcp-servers.md).

## Composer send button and delivery keys

`SessionPane::composer_actions` (`session_view/composer.rs`) puts one box at the composer's
end. Idle: Send. Running without a draft (or without run control): Stop. Running with run
control and a draft: Stop, then `split_send`, one primary control in two parts. The main
part does the selected delivery (`SessionPane::delivery`, Steer by default, or Queue) and
names it; the chevron (`send-delivery`) opens a menu with both, the selection checked.
The main part has the element id `composer-send` and `.test_support()`, so the driver and
headless tests find it (`send_a_prompt_by_id`).
Choosing one only changes the selection (`set_delivery`, which hands the focus back to the
prompt); nothing is sent. The selection is the preference `SendPrefs::queue_messages`, so every
session, the quick panel and the next start have it; it has no entry in Settings. The Session options panel has no delivery section. Both parts use
`kit::button` (pointer cursor; `inactive` while the session cannot take input).

Keys come from the Keybindings setting (`SendShortcut`, in a compact composer always
Enter; `send_shortcut`): its keys send (the selection while the agent works), the others
break the line, except in a compact composer, where Enter sends, Shift+Enter breaks the
line and Ctrl/Cmd+Enter opens the session in the main window. While the agent works, holding Alt (Option on macOS) turns the main part into
the other delivery (Steer <-> Queue: icon, label, tooltip and accessible name, at a fixed
width) until Alt is released; `session_composer` reads `window.modifiers()` only while the
split shows and only in the active window, so it redraws on modifier changes and nothing
sticks after the window loses the keyboard. Alt with a click on the main part (the click's
modifiers) or Alt with exactly the send keys sends that other delivery once (an ordinary
send when idle) and leaves the selection as it is: `keys::AlternateSend` is bound with no context to `alt-enter`, `alt-shift-enter` and
`alt-ctrl-enter` / `alt-cmd-enter`, and the composer acts only when its `shift` /
`secondary` match the setting (`SendShortcut::is_exactly`), and not while the slash list is
open. Settings → Keybindings, the main part's tooltip and the menu's hint read the same
`SendShortcut::keys`, `newline_keys` and `alternate_keys`.

## Drafts

The exact `/btw` token sends a temporary question on a supporting, directly connected
session. It uses the same composer and pending quotes, but not the ordinary prompt,
steer, or queue path. The whole draft is prefixed when picked from the palette; inline
completion replaces only the command token. Acceptance clears the unchanged revision
and matching quotes. A refusal before visible text returns missing input alongside newer
edits. The transcript list uses a separate auxiliary row, cleared by dismissal or explicit
reload, with copy feedback for just the side answer. Start refuses the exact token without
launching or consuming its draft. Session input validation is scoped to the current draft
revision, while connection readiness is derived from the current session.

A draft (text and attachments) belongs to a session, like its quotes: `AgentsStore` keeps it in
memory per `SessionKey` (`store/drafts.rs`: `draft`, `edit_draft`; dropped by `forget_draft`
when the session is deleted), so it outlives the pane and every window shows the same one.
The composer's input and `ComposerState::attachments` show it, and write through:

- `sync_draft` (`session_view/drafts.rs`) runs at the top of the pane's render and of a send.
  It compares `ComposerState::shown_draft` (session and `Draft::edit`) with the store and,
  when they differ, puts the session's draft in: the pane shows another session, another
  window changed the draft, or a message came back. It compares edits, not texts, because
  text an input method is still composing emits no `Change`. `set_value` clears the undo
  history, so undo never reaches another session's text; the cursor goes to the end without
  taking the focus.
- Every change goes to the store: `keep_text` on the input's `Change` and after a
  programmatic `set_value`, `clear_draft` on a send. `AttachmentHost::edit_attachments` changes
  the files of a named draft in the store, never from the composer's copy, which another
  window may have outdated.
- A file chooser and the reading of files end later: they carry the session of the draft that
  asked (`AttachmentHost::shown_draft`, `None` for the chat not started yet) and hold the
  composer until then, since the quick panel closes when the chooser takes the focus. Files
  for a session deleted meanwhile are dropped (`AgentsStore::draft_deleted`).
- The quick panel's chat that has not started yet has no session: its draft is the pane's
  (`ComposerState::next_chat` while a session is shown) and, between panel windows, the text
  in `QuickState::draft`. `show_started` empties it once the chat started.
- `OpenSessionEvent::Undelivered` (a steer or queue the agent refused, or no connection) puts
  the message back with `Draft::put_back`, before what was typed since. A failed prompt has
  its own card with Retry instead. A failed launch gives the start page its text and files
  back (`QmtApp::return_to_start`).

## Delegates of the next session

Options on the Start page (`render_options_panel`: a label beside its control, above it where
both do not fit; the panel is `kit::hung(..).inside()` and moves into the window, narrower
where that is less wide) has one line under Profile
for the profile's delegates, `launch_delegates_line` in `delegates.rs`. It is left out where
there is nothing to choose: a profile without delegates, a mesh target, an agent without the
methods, and until the delegates were read. Its button opens the delegate dialog a session has,
on `delegates_key`: the open session, or on the Start page the next one. There, choosing for a
delegate opens the model picker's own dialog (`DelegateDialog::picking`), which has the
delegate's effort and "Use profile default" instead of the launch's; Escape goes back from the
picker to the list to the prompt.

- The choices are the store's (`store/delegates.rs`, see [the agent connection](agent-connection.md)).
  `start_session` takes them all, so what is chosen while a session starts is for the one after
  it, and gives them back when the start fails, except where the user changed one since
  (`DelegateState::changed`), if only back to the default. A recipe still downloading for a delegate goes
  the same way: a start that succeeds forgets it, one picked during the start stays
  (`PendingPick::starting`).
- `LaunchError::Refused`: the session was created, but the agent refused a delegate's model or
  effort, so nothing was sent. The window goes back to the Start page with the text, the files
  and the choices, and `refusal_banner` says why while that agent is the one to start on and
  that choice is still made. Its buttons only change the choice. The next start goes on with the
  created session (`StartUi::refused`, `Prepared`) when folder, profile, workspace mode, servers
  and connection are the same and no server was edited (`McpServers::edits`: the session keeps
  the settings it was created with); otherwise it creates another and the empty one stays with
  the agent.

## Quoting messages

OpenSpec change `add-message-quotes`.

**Where quotes live.** Pending quotes belong to a session, not to a pane. `AgentsStore` keeps them in memory per `SessionKey` (`store/quotes.rs`: `quotes`, `add_quote`, `set_quote_comment`, `remove_quote`, `take_quotes`). They are dropped when the session is deleted and are not kept across a restart. So they stay with their session when the pane shows another one, and the main window and the quick panel show the same ones.

**Quoting a selection.**
- Agent replies (`agent_message`) and the user's own messages mark their `KeptMarkdown` `quotable` (with the pane) when the session takes prompts (`RenderCtx::quotable`, `view.access` is `None`).
- `Kept` records the quotable view the left button was last released in, and clears it on every left press (capture listeners on the view's wrapper). That view holds the end of the selection.
- Its text menu (`text_menu::open`, given the pane) is Copy, Select all, **Quote**. Quote calls `SessionPane::quote` with the window's selected text read when the menu opened, trimmed (what Copy copies). That adds a pending quote without a comment, then clears the selection. The list stays as it was; a comment is written there.
- Nothing floats over a selection. A floating Quote pill with an Alt+click shortcut, and a menu "Quote with comment", were tried and dropped.

**The dock.** Beside the waiting bubble, `quotes_bubble` (`session_view/quotes.rs`, a `halo_pill` with the count) toggles `quotes_panel`. That panel is built like the waiting panel; each row has the quote (three lines at most), a comment `Textarea` (one per quote id, created on first render, written to the store on every change; Escape closes the list and returns to the composer), a copy button (the quote as it is sent) and remove. Only one dock list is open at a time.

**Sending.**
- `send_session_prompt_as` counts quotes as a draft, so the button sends, steers or queues a prompt made only of quotes.
- After `readiness`, unless the text is a recognised command, the text becomes `compose_prompt(text, quotes)` (`session/quotes.rs`): each quote's lines prefixed with `> ` and its trimmed comment after a blank line, then a `---` rule and the trimmed typed text, parts separated by a blank line (the blank line keeps `---` a rule, not a heading underline).
- `take_quotes` clears the quotes. A refused send keeps them, and a command is sent alone.
- The prompt is still one text block; nothing is added on the wire. The user's own message shows the quotes as blockquotes above a rule, because user messages render Markdown.

## Dialogs and motion

Nothing slides in or out unless the user asked for that motion. gpui-kit's `Dialog` and
`AlertDialog` slide down from the window top by default, so every `open_dialog` /
`open_alert_dialog` sets `.entrance(kit::DIALOG_ENTRANCE)` (a fade in and out), or
`DialogEntrance::None` where it opens instantly (the title dialog, `session_titles.rs`).
gpui-kit's `Sheet` always slides and has no switch, so the app does not use it: the tools
of a session are a dialog (`session_tools::open_tools_dialog`). Motion that is not a
slide (the `+` icon's turn, the quick panel's open) is kept. Lists in a dialog use
`kit::card` / `kit::card_row` with the subtle hover tint, and paint the dialog's
background over the card's corners (`kit::corner_mask`, as `delegates.rs` and the MCP
servers dialog do) so a tinted first or last row keeps the rounding. A row's actions sit
behind a vertical ⋮ (`IconName::EllipsisVertical`) menu.

## Transcript rendering

`src/ui/session_view/` holds the row renderers as free functions over a `RenderCtx`
(`render_ctx.rs`; palette, syntax theme, `WeakEntity<SessionPane>`, density, expanded set, turn info). The
list is virtualized; row signatures are built from `Item.key`, `Item.rev` and the
`ToolCall::uid` (never reused, unlike an `Arc` address), so a row re-measures only when its item changed. Keep that
invariant when touching the projection (see [sessions.md](sessions.md)); a reply's signature
also has `body`, the start of its shown text. Markdown is
`src/ui/md.rs`, highlighted code `src/ui/code.rs` (cached by language, text and theme),
turn diffs `src/ui/turn_diff.rs`, diffs themselves `src/ui/diff_view.rs`, slash commands
`src/ui/slash.rs`.

On session changes the pane remembers the first visible transcript row by its stable key and
pixel offset, keyed by agent and session. The anchor stays in memory without keeping the
session open. If the first history window excludes it, the pane requests older pages one at
a time while they advance, stopping at the anchor, the end of available history, or a
paging error. A local notice uses a nearby visible message at its current screen offset,
if there is one. The default without a usable anchor is to follow the latest messages.
Manual scrolling, End, an explicit Find jump, sending a prompt and expanding a block take
precedence over a pending restore. While a saved place is being recovered, the pane shows a
bounded, read-only preview of recent measured prose when available, or one stable loading
placeholder. Wheel and touchpad movement during the wait applies once, relative to the
restored offset, after the live list measures the anchor. A newer navigation or an unavailable
anchor discards that movement rather than replaying it on unrelated rows. Neither automatic
nor manual history loading inserts a strip that moves the list.

**Message metadata.** Front matter of a user message (`util::split_front_matter`) and an
agent-message header of a reply (which replies have one: "Agent-message header" in
[sessions.md](sessions.md)) are not drawn. In developer mode `front_matter_toggle` shows them
as a YAML block with its own copy button (`render_front_matter`): beside Copy under a user
message, over the text of a reply. A waiting message with such a header shows and copies its body too
(`waiting_panel`), with the toggle over the text. The toggle of a header (`header_toggle`)
also has the muted words "Front matter attached" in the same button, so its panel
(`header_block`) has no heading; the user message keeps the bare icon and the "Message
metadata" heading. A header still held back while it streams has no toggle. "Copy response"
never includes a header. Find does not count a header, so `header_block` is
`KeptMarkdown::unsearched`: no match is painted in it.

**Diffs.** The turn changes panel and the expanded edit cards both show the kit's diff
viewer (`gpui_kit::component::diff`), used only through `src/ui/diff_view.rs`. Patch text is
built off render by `src/session/patch.rs` (`TurnPatch::build`, with `diffy`): one patch per
file section, carrying the whole text so the viewer folds unchanged runs
(`with_context_lines(Some(3))`, none for a viewer of edit snippets only: the kit folds per
viewer, so `DiffView` sets it from whether any section is whole-file text, and
`section_rows(text, fold)` counts rows the same way). Files are grouped by path relative to
the workspace (`TurnPatch::build(cwd, ..)`), so an absolute and a relative path of one file
are one file. Successive edits of one file compose with `diffy::apply` when the first is
whole-file text and every later edit is placed (an anchor, or its old text occurs exactly
once); else each edit is a section (`Change i of N`, the i-th edit of the file). A section's
key, the viewer's file name, is `f<file>` (one section) or `f<file>.<n>`: made from indexes,
not paths, so keys never collide with a file name; the path shown is `PatchFile::path`. That
holds for the headers the app writes; a patch a tool printed (`patch::from_unified`) keeps its
own headers, so the viewer names its file by the printed path, and `diff_view::parse` stores
the header and row metadata by the viewer's name (`diff.path()`), which is what `card_height`
and `render_header` look up. A
created empty file is kept (headers, no hunk). Line counts of every change (tool rows, edit
cards, turn panel) come from the same patch (`patch::diff_counts`, behind `diff_stats`).
`DiffView` holds the
`Entity<DiffState>` and the signature (the `uid` of each tool call) it was built from, so
files are replaced only when a call changes, never per frame or per scroll step. The panel's
`TurnDiff.view` is built when a turn opens (folds and scroll start fresh); when a running
turn's calls change, `DiffView::set_patch` replaces the files (the kit resets the viewport)
and scrolls back to the file that was at the top, read from the first header drawn in the
last frame, since the kit exposes no scroll position; `SessionPane.items.diff_cards`
holds one `DiffView` per expanded edit card (`sync_diff_cards`, run at the top of
`render_session`: created on expand, dropped on collapse or when the session changes), handed
to the row renderer through `RenderCtx.diff_cards`. An edit card is as tall as its diff, up
to `Density::diff_block_h` (scaled as code is), and scrolls beyond it: the kit's list
cannot size itself to its rows, so `diff_view::section_rows` counts the rows the kit
projects from each section's patch (hunk and fold rows, code rows per layout) and
`DiffView::card_height` sizes them as the kit does, in device pixels, from the window's rem. Keep `CONTEXT_LINES` and
`MIN_COLLAPSED_LINES` set on the state, or the count drifts from the drawing. When the
lines scroll sideways the kit's horizontal scrollbar lies over the viewer's bottom, so the
card adds `Scrollbar::width()`, scaled; overflow is estimated as the kit does (widest lines shaped
in the code font, plus gutters) against the card's width as last laid out
(`DiffView::width_probe`, a canvas that re-renders the pane when it changes). An edit card's
footer holds one control, the wrap toggle (`diff-wrap-<id>`; `wrap:<call id>` in `expanded`,
the shell card's key, present means wrapped), which turns on the kit's `soft_wrap`. A wrapped
card has no sideways scrollbar and its height counts wrapped rows: `section_layout` keeps the
text of every row shown (`WrapRow`, tabs expanded; skipped for a file whose patch text is over
`WRAP_TEXT_LIMIT`, which then takes the whole block, capped as always), and `wrapped_rows`
shapes each text at the card's text width (the kit's gutters and padding taken off, per column
in split; a row is as many lines as its taller side in split, the sum of both sides in
unified), cached per `WrapKey` (width, code font, layout) and dropped by `set_patch`. Until the
card has a width each row counts as one. The heights
travel in `RenderCtx.diff_card_h` and are part of the row signature, so a layout switch or a
folded file measures the card again. Colours come from `highlight::highlight_code` with the file's `language_for_path`, so
they match code blocks; `DiffView::sync` (each render) re-installs the highlighter when the
kit theme's highlight palette changed and follows `Prefs.diff_layout` (unified or split;
compact density stays unified). A file over `MAX_HIGHLIGHT_LINES` changed lines gets the
language `text` (no colours); word emphasis stays on, bounded per line by `MAX_LINE_LEN`
(the kit has no per-file switch). File headers show paths relative to the session's
workspace. The panel header's layout toggle and fold-all act on the state (the fold control
expands all files once any is folded, and folds only when all show); a file header's
whole row folds.

**Tool cards.** Every tool call opens as a card attached to its row, under the same header strip
(`tool_card_frame`). The calls with their own card (`has_own_card`): search hits grouped by file
(line gutter, match and context lines, language colours by path, queries marked; no heading, as the
row names the pattern and path: the footer is the tool's summary (`search_said`), then the
options as words after `·` (`search_options`: include glob, file
type, literal, ignore case, word, context lines, `max N`), and "Copy pattern" (a search icon)
before "Copy result"; a search that found nothing shows `empty_state`, a dim `SearchX` icon and "No
results found" centred where the hits would be), glob and `ls` path lists (empty: `FolderSearch`,
"No files found"; glob's `(0 matches)` is an empty path list, not text), the `index` outline, and the shell, read, fetch, skill and delegate cards (the delegate
card, `render_delegate_content`, shows the objective and, under a dim "Expected output" label, the
brief's `expected_output` before "Show details"; the rest of the brief stays behind it), and the
`question` card (`is_question`, `question_card`), like the Inbox's submitted card: per question
its header (upper case, dim), its text, then only the chosen answers as checked radio or checkbox
rows with their descriptions (`answer_row`; a typed answer quoted and marked "typed"), "Show other
options (N)" adding the rest dimmed (`<id>:q<ix>:all` in `expanded`), and a footer with the count
and "Copy result". Its row's subtitle is the answers (`question::row_summary`: `Header: A, B ·
Header: "typed"`), else the headers. A declined or cancelled question (the agent fails the call)
is the user's choice, not an error: a dim `CircleOff` status and "declined" / "cancelled" on the
row instead of the warning triangle, and every option shown unchecked; while it waits the row says
"waiting for you". A collapsed work group's warning count counts what its rows warn about
(`needs_attention`): a refused acceptance, not a declined question. A cut search or file list is
not a problem: the parser keeps it as `truncated` and drops the word from the summary text
(`summary_of`; the `find_references` "Results capped" line is the flag too), and the search and
file-list footers say "truncated" only in developer mode, in the footer's dim colour, never the
warning colour. Every other
call (MCP and other generic tools, failed calls without a card that shows errors) gets the generic
card, `tool_card` (`../src/ui/session_view/tool_cards.rs`), built like the shell card. Its heading
(`card_heading("›", …)`, as the shell's `$` and search's `/`) is the input laid out as JSON
(`ArgsView::fitted`, cut at `Density::args_lines` with "… N more lines" keyed `<id>:args`) with
"Copy parameters" (the input as pretty JSON). Then the result as it came, in a block as tall as the
shell's (`terminal_block_h`, "Show N more lines" past `output_lines`): JSON laid out to fit
(`JsonView::layout`; a shell envelope of a tool that is not the shell uses `ShellView::json`),
coloured by the theme over the frame's muted base, so punctuation the theme leaves uncoloured stays
quiet; text with terminal colours and its tab columns aligned (`TextView`). Lines wrap by default,
each under its hang (`Fitted::hangs`, `TextView::hangs`: the line is cut there into a fixed head and
a wrapping rest, `HighlightedLines::line_parts` / `ansi_line_parts`); `nowrap:<id>` in `expanded`
(the footer's wrap toggle) puts each line on one row with sideways scrolling. A failed call keeps
this order and its lines carry the shell's 2 px stderr gutter; collapsed, its row shows the error's
first line (`error_preview`, as `shell_preview` does for a shell call). The footer has the line
count and size, wrap and "Copy result" (the output exactly as it came). The row of a generic call
shows that line count where an edit shows `+N -M` (`result_meta`), and its subtitle comes from the
arguments, never the result (`tool_preview_raw`: the named keys first, then `arg_preview`, the
first text argument, else up to three numbers and flags as `key: value`). For a running MCP tool
identified by the session inventory, the collapsed row and composer activity bar instead show the
latest live progress text on one line; the expanded row still shows the input. An
`accept_delegation_result` call (ACP kind `edit`, but no file edit: `normalized_tool_name` and
`concrete_tool_name` keep its name) is "Accept result" with a commit icon. Its row names the
delegation it merges, joined by id through `RenderCtx::delegations` (`accepted_delegation`, part of
the row signature): the objective as the subtitle, the delegate as a pill that opens its child
session (`child_pill`, the delegate row's `link_pill`), the short result commit, then the outcome
(`AcceptView::row_note`: "N files", "already in …", or in the warning colour "conflict",
"refused", "nothing to accept", which also turn the status into the warning triangle,
`needs_attention`). Without a known delegation the subtitle is the short commit. Collapsed, a
conflict or refusal shows its reason under the row (`accept_preview`; of a refusal, the first
line). A refusal's message keeps every line of a hook's output (`AcceptView::parse`: the lines
after the first that are neither a changed path nor the worktree's), and the card shows it whole. Its card (`accept_card`) has
no arguments heading: the outcome line (`outcome_icon` instead of a chip: a green commit icon with
the new commit on its branch and parent; a dim check for "already integrated as"; a warning icon
and word for a conflict, refusal or nothing to accept), the worktree's archive and removal at its
end (`follow_up_status`, as a `/worktree merge`), a failed step's reason as a note under it
(`follow_up_note`), the changed files (or the ones that blocked it) as the merge card lists them,
eight before "… N more files" (`more_key`), and a footer with the counts by kind and "Copy
result". An outcome text the parser does not know stays the generic card. Cards list changed files
as source control panels do (`change_row`): the file icon, the folder dim and the name bright, and
the change as a letter (`kit::change_mark`: `A` success, `M` running amber, `D` danger), not a chip;
the approval card's files too. A warning inside a card is a `note`: a small triangle, the headline
in `p.warn` and the detail muted, on one line until clicked open, with an icon-only copy button
at its end (on hover, a check while `copied` is `<note key>#copy`; it copies the message as shown
and does not toggle the note) (its toggle and copy keys name the row, so the row signature sees
them; `tidy_workspace_error` drops the agent's repeated "workspace <id> was
archived but not removed:"), not an outlined `Alert`. `neutral_note` is the same line with a dim
info icon, for a caveat that asks for nothing. A patch-shaped result
(`git diff`) attaches to the header and reuses the edit card's diff view (`calls_with_diffs`,
`DiffView` in `diff_cards`). Nothing is parsed while rendering: the shape was decided in
`ToolCall::set_output` and the arguments in `ToolCall::set_input` (see [sessions.md](sessions.md)).
The shell card (`shell_card`) shows the bash-coloured command with its copy button and, when it differs
from the session's, the workdir (that heading is `shell_heading`, also shown over the text of a shell
call without the envelope, such as an error before the command ran). A call with an argument vector
shows `ToolCall::command()`: the program followed by its arguments, each quoted as one shell word.
What is a shell call is one rule shared with the parser (`result_view::is_shell_tool`, `strip_run`:
kind or name `shell`, `execute` or `bash`, any case, with an ACP `Run ` prefix). A shell result of any
other shape (parsed before the call was known as a shell call) is shown as text. The output from its end (`tail_clipped`-style: the last
`output_lines`, "N earlier lines" through `more_key`), stdout then stderr with a 2 px danger gutter
on stderr lines, and a footer with line counts, a wrap toggle (`wrap:<call id>` in `expanded`:
present means wrapped) and copy (stdout then stderr, no escapes). A collapsed failed shell call
shows `ShellView::preview` under its row. ANSI colours map to the palette in `ansi_color`. Below the
output, `shell_notes` (`shell-notes`) lists `ShellView::notes` in dim small text: a timeout's note, and
the agent's truncation notice with the full output's file when one was saved, or the error saving
it (with discarded overflow storage it names neither). A result with no notes draws nothing there.

**Image reads.** A read whose tool content holds an ACP `image` block (the agent's preview of an
image file it read; `_meta.querymt.imagePreview` gives the preview's and the original's size)
parses into `ToolCall::image` (`ToolImage::from_block`). Its Read file card
(`session_view/tools/read_image.rs`, `read-img-{call id}`) shows the preview fitted into
420x240 px, centred with its centred caption (the original's size and bytes); a click calls
`SessionPane::open_tool_image`, which emits `SessionPaneEvent::OpenToolImage`: the window that
owns the lightbox (the main window; a quick panel forwards it there and closes) calls
`show_tool_image` on its own pane, which opens the lightbox on the preview at once and asks
`_querymt/session/toolImage` (when the agent lists it, `ToolFetch::image`) for the original.
In the lightbox the preview is laid out at the original's size (`PreviewImage::size`) under a
spinner (`loading`); the arrived original (`SessionPaneEvent::ReplaceImage`, matched by
`PreviewImage::tool_call`) waits in `pending` and replaces the preview only once decoded
(`swap_decoded`), so the image never leaves the screen. A failed fetch drops the spinner and
keeps the preview. A read of an image file
without a preview (a session from before previews) offers "Open image", which opens the lightbox
when the original arrives. Loading and failure show under the image through the call's
`ContentFetch` (`Loading("image")`). The native transport allows frames up to the 64 MiB message
size, since the agent sends a whole original in one frame.

**Command rows.** `render_command` draws an `ItemKind::Command` (a slash command the agent runs
itself; see "Command rows" in [sessions.md](sessions.md)) as a record, not a message: a 1 px
`p.border` outline with the theme's corner radius (`RenderCtx.radius`, from `kit::radius`,
resolved once per frame), a `SquareSlash` icon, `/name` and its arguments (one line,
truncated) in the code face, and at the end a spinner while `Running` or a danger
`CircleAlert` when `Failed` (nothing when `Done`). The reply is, when the row has a `reply` (a successful `/worktree` reply decoded by
`WorktreeReply::decode`, or any other JSON reply as `WorktreeReply::Json`), a card from
`reply_card`: a table of workspaces, status badges with file lists, result/publish/merge commits and
changed paths as status letters and warnings as notes (see Tool cards; an entry names its baseline
commit, also without a result commit, which reads "no result commit"; a merge's outcome line opens
with an icon and ends with its `follow_up` as "archived" / "removed" icons and words, a failed step
in the warning colour with its reason as a note, apart from the warnings), a summary list,
a `/worktree gc` report (`WorktreeReply::Gc`, drawn by `gc_card` in
`tool_cards/worktree_gc.rs`: a headline with a `dry run` chip, one section per outcome with a
ghost `kit::button` heading (chevron, title, count; a `TriangleAlert` and the warning colour
for `recovery_needed`, `check_failed` and `refused`), a row per worktree with its full id in
the code face, its lifecycle, "N refs kept" and "now archived" / "would be archived", the kept
detail dim under it, expired refs by name, and the reply's note as a `neutral_note`; "Nothing to
collect" without entries; a report of at most 8 entries starts open, a larger one collapsed, and
the key `{row key}:gc-{section}` in `expanded` inverts that for its section; an open section
lists 20 rows, then `more_files` with the noun "worktree"), or coloured JSON (also for a `gc`
reply with an unknown action). Every expanded key naming the row is part of its signature. Otherwise it
is a `code_block` under the row (muted, danger when failed), clipped to the density's output lines with a "more" toggle
keyed by `more_key(item.key)` (part of the row signature), and a hover-only copy button
that copies the shown (indented) output. While the last row is a running command the
activity line reads "Running /name…".

**Delegate pill.** A delegate tool row carries a pill naming the target agent
(`delegate-pill-{call id}`). `PillState::of` picks its look: `Linked` (a child session is
known; the pill opens it) and `Inert` (no child and no stage) show an `ArrowUpRight` and the
target; `Queued` (`delegation_stage = "queued"`) shows a `Clock` and "target · queued" with a
tooltip (`QUEUED_PILL_TIP`) naming `[agent.delegation] max_parallel`; `Starting`
(`"executing"`, no child yet) shows an `Hourglass` and "target · starting". A pill without a
child stops mouse-down and click propagation, so clicking it neither toggles the tool card
nor changes the shown session; the rest of the header row still toggles the card.

**One fill per card.** An attached tool card's frame (`tool_card_frame` in
`session_view/tools.rs`) is the only part of the card that paints `p.bg`; the blocks inside it
(`FadingScroll`, `flat_frame`, `flat_note`, `card_heading`, the flat code card of
`code.rs`, whose `card_fill(p, flat)` is `None` when flat and `p.bg` for a standalone card)
paint no fill. Over a translucent palette (the quick panel over a material) each extra
`p.bg` layer would darken the material again; over an opaque one removing them changes no
pixel. Do not add a background to a block inside a card. The edit card's diff viewer
(`DiffView::element(.., card = true)`) overrides the kit's own `theme.background` fill with a
transparent one and does not pin its headers (a pinned header takes the diff's background,
which would then be see-through); the line tints and hunk separators the kit draws are raised
bits that tint the card and stay. The other surfaces of the conversation over a material (the activity dock's
`dock_fill`, floating boxes' `kit::overlay_fill`, a permission summary's
`inbox::summary_fill`) are in [quick-panel.md](quick-panel.md), "Look and motion".

### Detached remote session notice

When a remote session's load says its owner node did not answer (`view.remote_link` with
`detached`; state and reconnect rules in [sessions.md](sessions.md), "Detached remote
sessions"), `SessionPane::reconnect_notice` (`src/ui/session_view/chrome.rs`) draws a row between
the dock and the composer (`session-detached`): a `WifiOff` icon and
`detached_notice_text`, "{node} is unreachable — showing the last saved copy." or, after
a manual reconnect that did not attach, "{node} is still unreachable." It names the node
(label, else id), never says "Error", and does not disable the composer (the agent connects
the owner on demand). When `OpenSession::can_reconnect` it has a ghost `Reconnect` button
(`session-reconnect`, accessibility label "Reconnect to {node}", loading while a manual
reconnect runs) that calls `SessionPane::reconnect` (`ReconnectOrigin::Manual`); in the focus
order it sits right before the composer. `SessionPane` also observes window activation
(`src/ui/session_pane.rs`): when its window becomes active it asks its session for an
`ReconnectOrigin::Automatic` reconnect, which the session's gate may refuse. Tests:
`detached_tests` in `session_view/chrome/tests.rs`.

User and assistant Markdown rows discover session UUIDs as they render, not by scanning
history. Verified links open in the current pane with Back to the source; unresolved IDs
remain text. The hover card shows the title, then location, task progress, and known
resolution, archive, and pin states. A sustained hover requests compact status and the
last completed turn via `querymt/session/lookup`. `You` and `Agent` use distinct theme
accents. The tooltip's visible prepaint owns the hover lifetime, so remote excerpts do
not survive it. Brief hovers, unresolved IDs, and agents without lookup support never
request a turn preview.

## Mermaid diagrams

Closed `mermaid` fences in transcript Markdown are drawn as diagrams (spec:
`openspec/specs/mermaid-diagrams`; history in `openspec/changes/archive/2026-11-25-render-mermaid-diagrams`).

- **Interception** (`src/ui/md.rs`, `styled`): the block parser turns a `Node::Code` whose
  language is `mermaid` (case-insensitive) into the custom `MERMAID_BLOCK` with
  `.text(body)`, but only when `fence_closed` finds the closing fence (same fence character,
  at least as long as the opener). An open fence is an unclosed code node running to the end
  of the document, so it stays a native code block while streaming and becomes a diagram when
  the closing fence arrives. Other languages are untouched.
- **Card** (`MermaidCard` in `md.rs`): the code block's frame and `header_row` (shared with the
  code-block header), with `mermaid`, the zoom controls (`−`, the percentage of natural size,
  `+`, `Fit`; diagram view only, tooltips name the gestures), a Diagram / Source toggle and
  `CopyButton`, which always copies the body. Card state is a `CardModes` owned by `Kept`
  (`SourceShown`, an `Arc<Mutex<_>>` because the block renderer must be `Send + Sync`): the
  `source` id set and `views`, the `mermaid::Views` store of zoom/pan and measures. It survives
  rows being rebuilt and is cleared by `Kept::clear`. The old Fit / 100% toggle, its scroller,
  `diagram_actual`, `natural_size` and `ACTUAL_MAX_HEIGHT` are gone.
- **Fit and height cap**: a diagram starts at `mermaid::fit_scale`, the largest scale no greater
  than 1 that fits the card's width and `MAX_H` = 480px, never scaled up. The diagram area is
  that size, so the row height is final at first layout (a 1200px diagram is a 480px area at 40%).
- **Zoom and pan** (`Viewport { zoom, x, y }` per block, design D7): `zoom` is relative to Fit
  (so a resize keeps it), `(x, y)` is the paint offset inside the area. Range `1 ..= max(4,
  2 / fit)`. Pure maths (`zoom_about` keeps the pointer's point fixed, `clamp` limits the offset
  to the diagram edges and centres an axis it does not fill) is unit tested. Zoom and pan change
  only the paint origin and scale inside the content mask: never layout, never the element's
  size, so the card and the rows below do not move. `ViewHandle` is one block's entry in the
  shared store; the element writes its `Metrics` (fit, area) in `prepaint` and refreshes when
  they change, which is how the header buttons know the centre, limits and percentage.
- **Wheel ownership**: only Cmd+wheel (Ctrl off macOS, `Modifiers::secondary`) and trackpad
  pinch belong to the diagram. `DiagramElement::register_input` adds bubble-phase handlers over a
  hitbox; the transcript `list` registers its scroll handler before painting its children, so the
  child runs first and `stop_propagation` keeps the list from scrolling. A plain wheel or
  scroll does nothing there and reaches the list, so scrolling never sticks on a diagram. Wheel up
  zooms in (`exp(dy * 0.0025)` per pixel, 1.1 per line notch; the design's sign was DOM
  convention), a pinch by `1 + delta`, the buttons by 1.25 about the area's centre.
- **Smooth-scroll bypass** (`SmoothScroll::install`, `smooth_scroll.rs`): the capture handler
  swallows wheel notches and replays them over later frames with whatever modifiers are held then,
  so releasing Cmd mid-notch would turn a zoom into transcript scrolling. Events with the
  platform or control modifier are now left alone (and drop any running scroll tail).
- **Drag and selection**: a left press over the hitbox calls
  `GlobalState::suppress_text_selection` (as buttons do) so the window-level selection does not
  start; a drag pans while `zoom > 1` (cursor Grab / Grabbing, drag state in `Views`); a
  double-click returns to Fit.
- **Fallback**: a parse error, unsupported type or limit error (`mermaid::Unavailable`) shows
  the source as plain lines plus `Diagram not drawn: <reason>`, with the toggle hidden. Never
  an empty card.
- **Layout and cache** (`src/ui/mermaid.rs`): `mermaid::scene` parses and lays out with `limu`,
  measured by GPUI's text system (`paint::TextMeasurer`) in the app fonts, and caches the
  result (a 128 entry LRU keyed by source and fonts; failures are cached too). The card calls
  it while rendering, so a diagram's size is known when its row is first laid out and the
  transcript does not jump.
- **Element**: `DiagramElement` reports the scene size scaled down to the available width and
  the height cap, never up; a resize only changes the fit. It sits in a flex row, where an item is
  no narrower than its min-content width, so it has `min_size.width = 0` and answers a
  min-content measure with 0 (otherwise it kept its natural width and the card cut it off on
  both sides).
- **Theme**: `mermaid::look(&Palette)` maps the palette onto limu's `Theme` with
  `theme_only`, so author colours are ignored. It is applied at paint, so a theme switch
  recolours without re-laying out.
- **Painter**: `src/ui/mermaid/paint.rs` and `svg.rs` are a port of `limu-gpui` 0.2.1 (MIT),
  which does not build against the GPUI that gpui-kit 0.12 pinned (a pre-release with no lyon path
  options; not retried against the official `gpui` 0.3.0 that gpui-kit 1.0 uses). Only `limu` is a dependency; all limu calls stay inside `src/ui/mermaid`. Revisit
  when a limu-gpui release supports the pinned GPUI.
- **Known limitation (wasm)**: rotated labels and halos are painted as SVG text shaped by
  usvg, which uses system fonts that the web build lacks, so they may be missing there
  (axis titles, swimlane names).
- **Find**: a diagram's text is its body (`.text(body)`), so `add-session-find` counts matches
  in it but cannot paint highlights inside the card.

## Find in session

Cmd+F (Ctrl+F elsewhere) opens a find bar over the main window's transcript (OpenSpec change
`add-session-find`; "design Dn" below is that change's `design.md`). Tier 1 searches user messages and agent replies. Tier 2 (reasoning, tool output,
auto-expansion) is not built yet.

Two layers, because the transcript is virtualized and rows outside the viewport have no
elements (D1):

- **Data** (`src/ui/find.rs`): `FindIndex` counts and orders matches from the session's
  `Item`s without building any element. `views_of(item)` lists the Markdown views an item
  shows (`umd-{key}` for a user message with front matter split off and trimmed, `md-{key}`
  for a reply without its agent-message header) and the row renderers take their ids and text
  from the same helpers (`user_view_id`, `reply_view_id`, `user_body`, `Item::reply`), so search cannot drift from rendering (D2).
  `searchable_text` rebuilds `TextViewState::rendered_text()` from the Markdown tree (soft
  breaks become spaces, inline tags vanish, tables and Mermaid keep their source because they
  are custom blocks); a corpus test in `md.rs` renders fixtures and requires equal match
  counts. `FindIndex` caches each item's counts with its `stamp` (`rev` and the start of a
  reply's body), so a streaming notify re-reads only the item whose `stamp` changed (D3). The current match is a `FindMatch { item_key, view_id,
  occurrence }`, found again after every recompute; if it is gone the next match in order
  takes over.
- **Paint** (`src/ui/md.rs`): `Kept::set_find` holds a `FindQuery` (query, current match,
  two accent alphas). `Kept::state` runs the same `Matcher` over a built view's
  `rendered_text()` and calls `set_range_highlights` and `reveal_range`. A per-view stamp
  (find generation, `RenderedText`) makes this idempotent, so render never notifies in a
  loop. A missing occurrence paints without a current match and reveals the first one (D2).
  Tables and Mermaid blocks are counted but not painted (gpui-base leaves custom blocks
  unpainted); the reveal still scrolls to them.

The matcher (`Matcher`, `match_ranges`) is a case-insensitive literal match. A whitespace run
in the query matches spaces and tabs, never a newline, so a match stays in one block. Case
folding is per char with a byte map back into the text, so offsets stay on char boundaries.

The bar and its state live on `SessionPane` (`items.find: Option<FindBar>`, in `find.rs`):

- **Keys** (D5): `FindInSession` in `keys.rs` is bound to `cmd-f` / `ctrl-f` with no context.
  `QmtApp` handles it only for `Page::Session` with the palette closed. The composer is not
  searchable, so gpui-base's `Input` binding for the same key propagates to it. The quick
  panel's root does not handle the action, so the shortcut does nothing there.
- **Bar**: a popover-class surface (`popover` fill, hairline, overlay shadow) at the
  transcript's top right, with the query `Input`, `n of m` / `No results`, previous, next and
  close buttons (ids `find-bar`, `find-label`, `find-prev`, `find-next`, `find-close`). The
  arrows are disabled with no matches. Enter and Shift+Enter step (`InputEvent::PressEnter {
  shift }`). Enter also reports a `Change` with the text unchanged, so `find_query_changed`
  ignores a change that does not alter the query.
- **Navigation** (D4): `scroll_to_reveal_item` for the current match's row, then
  `pause_following_tail`; the highlight pass reveals the line inside a tall reply. On a query
  change the current match is the first one at or below the item at the viewport's top (else
  the first overall). Typing therefore picks a match near the reading position, and a
  transcript that is following its tail starts from the first match overall.
- **Closing**: the bar's `capture_action(Escape)` closes it and stops the key, so the app's
  double-Escape tracker in `mod.rs` never counts that press. Closing clears every highlight
  (`Kept::set_find(None)`), keeps the scroll position and returns focus to the composer, or
  blurs the window when the session takes no input. `SessionPane::show` and `clear` close it.
- **Streaming**: the pane's session observer calls `sync_find`, which only runs while the bar
  is open and never scrolls.

## Shared pieces

- **Recipes in the model picker** (`src/ui/model_picker/recipes.rs`, `src/store/recipes.rs`):
  everything is gated on `AgentsStore::supports_recipes` (`querymt/recipes/preview` in
  `querymt/capabilities`); without it cached files have no "No recipe" mark
  and a pasted URL is search text.
  - Store: `Model::recipe()` (`RecipeInfo`, parsed from `raw["recipe"]`: `provider_type`,
    `support` (`supported` / `unsupported` / `unknown`), `support_reason` and `pin`
    (`RecipePin { artifact, signer, trusted }`)), `Model::default_recipe()`,
    `Model::takes_recipes()` (the agent says recipes apply to this cached file's provider).
    An entry is one recipe on one provider (its `Model::provider`);
    `recipe_provider_count` counts the providers that list a recipe id, `mark_pin_trusted`
    sets `pin.trusted` on its rows until the list is read again.
    Per agent `AgentRuntime.models_state.recipes` (`RecipeState`): `downloads` (id → `DownloadView`:
    downloading, failed, no space), `started` (downloads this app started), the one `pending`
    (`PendingPick { recipe_id, key, target: PickTarget }`) and `notices`. `recipe_row_state`
    gives the row's `RowState`. `querymt/recipes/downloadProgress` goes to `on_recipe_progress`;
    `completed` applies the pending pick through `set_session_option`, `choose_launch_model` or,
    for a delegate's route (`Target::Launch { delegate: Some((owner, delegate)), .. }`, set by
    `picker_target` while the delegate dialog picks), `set_delegate_route`, unless the target's
    model changed since (compared by selection key; `delegate_route_key` for a route), then
    re-reads models. Any pick made in the picker (`pick_model`) calls `forget_pending_pick`
    with the picker's own `PickTarget` first, which drops the pending pick only when it waits
    for that same session, mode or delegate (`PickTarget::same_target`): a session's model is
    only confirmed by the agent later, so the key comparison alone would miss "another model
    chosen meanwhile". After "Add and download" the picker keeps `RecipeUi::wanted` (the new
    row's key) until the reloaded list has the row, then puts the highlight on it; moving the
    highlight (arrow keys or mouse), a new search or closing drops it. `connect` and `disconnect` reset `RecipeState`: the new connection's model
    list says what still downloads. `take_recipe_notices` is drained by `QmtApp`'s store
    observer, which shows a notification only when the picker is closed.
  - Picker: a recipe is listed under "This machine" when its files are on the disk, else under
    "Download" (`model_sources`, below); the search matches it by title, id, variant name,
    `model_file` and `model_repo`. A recipe and its variants are one row per provider and node, also in
    Recent and in search (`RecipeGroup`): the row stands for one entry (`row_entry`: the first
    of `preferred_entries` it has (one the user marked, the chosen one, the pending pick's), else the first entry its provider supports, the recipe as written before its variants,
    else the first; in search the best match, except that a match of the recipe as written
    shows the row's usual entry), so highlight and Enter work on an ordinary model key. `options.rs` has the
    row's options: `option_button` names the entry the row stands for and opens the menu
    (`OptionMenu`, drawn in place with `deferred` and `anchored`, not a kit menu: the keyboard
    stays in the search field, whose captured Right, Up, Down, Enter, Left and Escape drive it;
    Tab closes it, and `rows` drops it when its row is no longer listed).
    `choose_option`: on the disk it is used (`use_model`, which leaves the picker open for
    another option of the model in use); else `mark_option` only makes the row stand for it
    (`RecipeUi::marked`, cleared with the picker) and, while the recipe downloads for this
    target, changes the pending pick's key (`change_pending_pick`): variants share the files,
    `recipes/download` takes the recipe's id. The sentences are `OptionSettings::sentence`
    (`recipe_settings.rs`), read when the menu opens. A cached file whose
    `default_recipe` is listed has no row, in the Recent group either (unless it is the current
    model); one without gets the "No recipe" mark, only when its entry has `takes_recipes`
    (a file under another engine has none).
    A recipe listed under more than one provider has one row per provider, each with the
    provider's name as a tag (`RowFacts::provider`); with one provider the row shows no name.
    A row whose `support` is `unsupported` says "Not supported: <reason>", is listed after the
    other recipes of its source, and has no action: `activate_recipe` returns before anything is
    sent and the action line reads the reason. A row with an untrusted `pin` has a
    shield mark. What a row says is `row_facts`: the title, one line in words and the state.
    Enter on a recipe row or its download button (`activate_recipe`): pick when ready, start
    the download when missing or failed, nothing while downloading or while another recipe
    downloads. A click on the row picks what is ready and never downloads (`click_recipe`). A
    peer's recipe is picked when `pickable_entry` allows it (ready, supported) and does nothing
    otherwise: nothing is downloaded, trusted or cancelled on another node. On a
    row with an untrusted pin Enter first calls `querymt/recipes/trustProvider` (`ask_trust`);
    when the agent trusts it, `act_on_recipe` follows with the row as trusted.
    Cmd/Ctrl+Backspace is captured as the search field's `DeleteToBeginningOfLine` /
    `DeleteToPreviousWordStart` action and cancels the highlighted download; the row has a
    "Cancel" button. Row problems are words: "Download failed" and the cause, "No disk space" and what is
    needed, "<recipe> is downloading".
  - States of `RecipeUi`: `preview` (`Reading` / `Failed` / `Ready`; a pasted `https://` or
    `qmt://recipe/` text, read after 300 ms, one request at a time, an older answer dropped; a
    saved unchanged recipe is shown as its row; Enter adds then acts on the row; `preview_seq` is
     bumped when the preview changes and when the picker opens or closes, and an add whose
     answer comes after that, or when the picker chooses for another target
     (`same_target` on `pick_target`), saves and reloads the list but does not pick or clear
     the search; a successful late add leaves a still-shown preview's Add usable again
     (`adding` cleared), and a failed late add after a target change is shown as the
     preview's failure instead of being dropped) and `details`
    (`Loading` / `Failed` / `Ready`; "About this recipe", Cmd/Ctrl+I or the row's button; main
    window only, `is_dialog`; not for a peer's recipe; facts only, Up and Down scroll; `Details::seq` counts the
    openings of the details (`RecipeUi::details_seq`), and an answer to a request of another
    opening, `Remove` included, does not change them (`details_opened_as`), though a removal
    still reloads the list; "Copy link", "Copy as TOML", "Remove" with an in-place confirmation for saved
    recipes; the details also show the provider type, the row's provider and, for a pin, the
    artifact, its digest, the signer and whether it is trusted: `provider_lines`),
    and `trust` (`TrustPrompt`, the `TrustPin` state: the agent answered
    `provider_confirmation_required`; the artifact, digest, the recipe's signer and the
    signature result replace the list, with "Trust and continue" (`confirm_trust`, calls again
    with `confirm = true`, then the row's action follows) and "Cancel" (`leave_trust`); Up/Down
    switch `on_confirm` (`move_trust_choice`; "Cancel" is chosen when the state opens), the
    chosen button has the accent border and the action line names it, Enter activates it
    (`enter_trust`); another error shows its message with "Cancel" only). `trust_seq` is bumped
    when the picker opens, closes or picks another model, so a late `trustProvider` answer to
    an abandoned Enter does nothing. The preview reads
    `targets` (`PreviewTarget { provider, model_id, support, support_reason, pin }`, supported
    first) instead of `model_id`: it names the provider type and the pinned artifact; with one
    supported target Enter adds and acts as before, with several (or an unsupported one) the
    action reads "Add" and Enter saves, clears the search and highlights the first row without
    choosing; with a `problem` and no targets Enter does nothing.
    `close()` leaves the question, then the details first (Escape), then closes the picker.

- **Model picker** (`src/ui/model_picker.rs`; its groups and rows are in `model_picker/rows.rs`, recipe rows, previews and pinned builds in `recipes.rs`, recipe details in `details.rs`, the search line and listing errors in `search.rs`, the column of sources in `column.rs`, the dialog, the sheet and the effort line in `card.rs`): one `ModelPicker` entity for the main
  window and the quick panel. Every pick emits `ModelPickerEvent::Picked { key }`. For
  `Target::Session` the picker has already set the session's model; for
  `Target::Launch { agent, local, mode }` the event is all that happens and the caller decides
  (Start and setup call `choose_launch_model` with the launch mode, the quick panel with
  its `mode_now`; a delegate route has `mode: None` and writes neither a mode's pick nor
  `recent_models`). The mode of a `Target::Launch` is only used to resolve the current model
  (`launch_model(agent, mode)`). A pick with `Target::Session` goes through
  `AgentsStore::set_session_option`, which calls `note_pick` with the session's mode; the
  session remembers it for that mode once the agent confirms it.
  - *Sources* (`src/store/model_sources.rs`): `AgentsStore::model_source` says where a model
    is listed: `Source::Provider` (the agent's own), `Here` (cached files, recipes on the
    disk), `Node` (a mesh peer, everything it serves) or `Download` (recipes to download),
    and whether it is listed apart there: a missing recipe with fit `no`, a peer's recipe that
    is not on its disk (a download that runs or failed never is). `models_by_source` groups
    in the order of that list, `sort_for_sources` orders a source's models.
  - *Groups* (`ModelPicker::groups`, no search): "Recent" (`recent_rows`: the current model,
    then the delegate's override or `AgentsStore::recent_models(agent)`, the last picks from
    every surface; de-duplicated, `RECENT_MODELS` (ten) rows at most), then a group per
    source, cut at `GROUP_ROW_LIMIT`. A recent model is not repeated under its source. No row
    names a mode. What a source lists apart is a `Kind::Apart` group: its first row
    (`apart_row`, a `Pickable` with `apart`) shows and hides the others (`toggle_apart`;
    `apart_toggled` holds the sources that differ from the default, closed without a search,
    open with one, and is cleared with the search).
  - *Column* (`column.rs`, only the main window's dialog: `has_column`, `is_dialog` is set by
    the frame): `source_lines` has "Recent" and a line per source with its count, plus a
    provider that could not be listed; `source` is the one shown (`None`: "Recent", so on
    every opening). `groups` then returns that source alone, without a heading and cut at
    `SOURCE_ROW_LIMIT` (never the current model), its recent models included. While searching
    the first line is "All matches", the lines count matches and `narrowed` filters; it falls
    back to all when the source has no match and is cleared with the search. `step_source` is
    Tab / Shift+Tab, captured in the search field as `IndentInline` / `OutdentInline`
    (`next_source`); without the column (the quick panel) `jump_source` moves the highlight to the
    next group. Setup and the delegate dialog do not `open` the picker and keep Tab for the focus. The usage
    of the agent's accounts is on the lines, not on rows, and `source_note` says it in words over the
    list. With fewer than `FEW_RECENT` recent models `ready_models` fills the list
    (`Kind::AlsoReady`). `show_wanted` shows the source of a recipe just added, and
    of the highlighted one when its download ended.
  - *Effort without effect* (`src/store/recipe_settings.rs`): `AgentsStore::effort_unused(agent,
    model)` is the reason when the settings of a llama.cpp recipe of this machine (`sets`, a
    variant's over them, from `querymt/recipes/get`) have `enable_thinking = false`; `None` also
    when that is not known. `model_picker::effort_unused` asks for the settings too, once per
    recipe and connection (`RecipeState::settings`). The effort line, the delegate dialog, the
    quick panel's two labels and Cmd/Ctrl+T (`SessionPane::cycle_reasoning`, Start) are inert
    then; nothing changes the effort that was chosen.
  - *Cost*: `groups` reads and ranks every entry, so a frame calls it as rarely as it can
    (`card` counts the lines once). There is no virtual list; the limits keep it short.
  - *Highlight* is a selection key (`cursor: RefCell<Option<String>>`), resolved against
    `pickable()` at every use, so a refresh or a node leaving cannot move it. `rows()` pins
    the key it draws the highlight on (the default too), so a reordered list or a model
    coming back does not move it either. The default
    (`cursor_at`): first row of the search, else the first recent row that is not the
    current model, else the current model, else the first row. `model_row` moves it on
    `on_mouse_move` (not `on_hover`, which fires when rows scroll under a resting pointer);
    the row has no hover fill of its own. `open`, `clear_query`, `restart_highlight` (setup
    opening) and a search change clear the key and set `reveal_cursor`, which the next `rows()` turns into a scroll to the default row; so does a highlighted model leaving the list.
    `rows()` builds the groups once per frame and derives `pickable` and the cursor from
    that copy (`pickable_of`).
  - *Search* covers all sources: `Kind::Ready` ("Ready to use") and `Kind::ToDownload`, each
    in `rank_tiered` order (match quality, ties in catalog order), the one with the best score
    first ("Ready to use" on a tie), then what is listed apart. Nothing recent is scored up.
  - *Usage*: the launch's placement (`local`) determines whether the agent's mesh usage
    applies. The picker shows remote host and provider-wide grant usage once per provider
    and peer, on the first row of that provider, and model-specific quotas on their rows. The
    agent's own account is on its provider's heading, or on the provider's first row where no
    heading shows it. Visible surfaces request these
    reads after rendering. One wakeup per agent tracks the earliest reset, expiry or retry,
    rather than notifying the whole store every second.
- **Models per mode** (`src/store/prefs.rs`, `src/store/models.rs`): `Prefs::mode_picks` (agent -> mode -> selection key
  of the model last picked in that mode). `recent_models` (ten picks per agent, newest
  first) and `launch_models` (the model last chosen for new sessions; the fallback for a mode
  without a pick, and what setup's Model check reads) keep their meaning.
  `AgentsStore::note_pick(agent, mode: Option<&str>, key)` is the one writer of the first
  two: it fronts `key` in `recent_models` and, with a mode, sets `mode_picks[agent][mode]`,
  then saves. Callers: `choose_launch_model(agent, mode, key)` (Start, setup, the quick panel
  before its first prompt; it also writes `launch_models`) and `set_session_option` for a
  `model` (a pick in a session, with `SessionView::mode`). `launch`, `send_prompt`, opening a
  session, the switch after a mode change and delegate picks write nothing. Readers:
  `mode_pick(agent, mode)` (resolved with `find_model_exact`: a model whose machine is gone is
  absent), `launch_model(agent, mode)` (`mode_pick`, else `launch_models[agent]` with
  `find_model`'s bare-id fallback, else the first catalog model; Start (`start_model`), the
  window header (`chrome.rs`), the picker's chosen row and the quick panel's label all read
  it, so a mode change shows at once) and `recent_models(agent)`. Deleting an agent drops its
  `launch_models` and `mode_picks`.
- **A session follows its mode** (`src/session/open.rs`, `AgentsStore::follow_mode`):
  `set_session_option` recognises the mode option (an empty `config_id`, or the id of
  `SessionView::mode_option`), calls `OpenSession::leave_mode(reported)`, which writes the
  session's *intended model* (the last model change asked for while unconfirmed or waiting,
  else the reported model) under the current mode in the session's memory and returns it,
  and passes it as `follow` to `OpenSession::set_option`; that emits
  `OpenSessionEvent::ModeChanged { mode, before }` only when the agent confirmed the change.
  `apply_config`, `current_mode_update` and loads never emit it, so a mode change from
  elsewhere never switches the model. `follow_mode` does nothing when the session is no
  longer in that mode; otherwise the target is the first of the session's memory for the mode
  (`OpenSession::mode_model`), `mode_pick`, and `before` that the catalog resolves. It sends
  the target unless the agent reports the session on it and no model change is pending (a
  pending one is superseded, so Tab back before it is confirmed still returns), whatever
  model the agent moved the session to (the agent keeps its own per-session mode bindings and
  moves the model on every mode change). It writes no preference. A confirmed model change
  writes its key under the mode current at confirmation, unless a mode change is unconfirmed
  (the shown mode may already be the destination, whose memory the follow reads). Model
  changes are serialized per session: while `model` is in `pending_options`, `set_option("model", …)` only stores
  `model_wanted` (the last wins) and `send_model_wanted` sends it when the pending one ends,
  success or not, unless the session is on it. The session's model control (the composer's
  model pill, the quick panel's header label, `open_model_picker`, `swap_model`, and
  `set_session_option` for `model`) is busy while the mode option is pending
  (`SessionView::mode_change_pending`), so a pick always belongs to the confirmed mode. A
  mode change during a running turn sends the same requests as an idle one.
  `PickerFrame::Card` (the main window's dialog) has the title with the model chosen now,
  the column, the effort line, what Enter does (`enter_hint`), close button and Done; `PickerFrame::Sheet` (the quick panel) is the search row and the list.
  In a compact `SessionPane` the model and effort are the panel header's text and the mode
  is the composer's name (`SessionPane::run_labels`, `mode_name`), not chips.
- **Badges** (`src/ui/kit.rs`): `badged` puts one tag (`badge_tag`) at the right of a
  control's top edge, at a `BadgeSize`. Only the main window's model pills and mode button
  use it, through `badged_tone` (`BadgeSize::TOOLBAR`, cut out with `surface`). The quick
  panel's bar has no badges: its mode and reasoning are labels in a row under the input
  (see the quick panel's bar in `quick-panel.md`).
- **Keys** (`src/ui/keys.rs`): actions (`NewSession`, `ToggleSessionSwitcher`,
  `ToggleCommandPalette`, `UndoWorkspace`, `OpenModelPicker`, `OpenSidebarSession { index }`, …) bound with no key
  context so they reach `QmtApp`'s root even with nothing focused; Cmd on macOS, Ctrl
  elsewhere. `ToggleSessionSwitcher` and `OpenSidebarSession` are also handled by the quick
  panel's root (its session list and its sessions by number); the panel is its own window,
  so the two roots never see each other's keys. `ChooseFolder` (Cmd/Ctrl+O) is handled by the
  quick panel only; Cmd/Ctrl+K is not bound. Text inputs keep their own deeper bindings.
  Plain Page Up and Page Down use the `SessionPaging` context only on Sessions and the
  open conversation. They scroll by 90% of the visible list height, excluding the floating
  composer. The search and a single visual line of draft keep focus; a wrapped or multiline
  draft keeps the keys. The quick panel shares transcript paging while no sheet is open.
  Plain Home and End work only with the shell itself focused (click a blank transcript
  margin or the space beside the Sessions heading), never inside an input. Home goes to
  the first loaded row; after older turns arrive, press Home again to reach them. End
  goes to the last displayed row and resumes following the transcript.
  On the Setup page the app shortcuts
  (sidebar, new session, palette, sidebar sessions) do nothing. The palette's entries
  are `PaletteTarget`s (`keys/palette.rs`); on a session page it offers "Show tools"
  (`PaletteTarget::ShowTools(key)`, keywords mcp / servers / inventory) when
  `session_tools::offered_for` allows, which opens the session's tools dialog.
- **Palette scopes** (`src/ui/keys/palette.rs`; spec `openspec/specs/command-palette`, design in
  the archived `gpui-palette-quick-open` change): one overlay, three scopes chosen by the search's
  first character through the pure `scope_of(query) -> (Scope, text)`; nothing is stored,
  so deleting the prefix returns to sessions. No prefix: sessions (Cmd/Ctrl+P,
  `ToggleSessionSwitcher`). `>`: commands, i.e. Actions, Slash commands, Go to
  (Cmd/Ctrl+Shift+P, `ToggleCommandPalette`, which opens with `>`). `/` or `>/`: the open
  session's slash commands only (`slash_group`, shared with the command scope); on the
  session page of a session still launching (`pane.session()` is `None`) it is empty with
  "Slash commands need an open session.", while "This session has no commands." is only for an
  open session without any. Spaces before
  a prefix and between `>` and `/` are ignored; the prefix is not matched. A shortcut pressed
  while the palette shows its scope closes it, in another scope switches to it, over the theme
  list closes it and puts the previous theme back (`toggle_palette(scope, …)`; switching
  replaces the search with the scope's prefix). The placeholder names the scope ("Search
  sessions…", "Search actions, commands and pages…", "Search slash commands…", "Search
  themes…"). Escape with only a prefix typed closes (the kit's Escape would clear it first).
  The session scope (`session_rows`, `session_groups`) lists top-level sessions
  (`SessionSummary::root`) of connected agents from `AgentsStore::all_sessions` (a mesh
  peer's only when the app lists that peer), not only the sidebar's, ordered by
  `Nav::shown` (the sessions the main window showed since start, latest first, at most 100,
  kept by `sync_route`), then `Prefs::recent_sessions`, then open (`SessionSummary::open`)
  before resolved or archived, then `updated_at` newest first; at most 50 rows
  (`SESSION_ROWS`), a search ranks all sessions (`rank_tiered`: title, then workspace and
  agent as keywords) before the cut. A row's description is the workspace, plus `· agent`
  when more than one agent is connected; archived rows are marked "Archived", resolved ones
  "Resolved". A row whose session is running (`SessionSummary::running`) ends its first line
  with the sidebar's spinner (`PaletteEntry::busy`, keyed by session id). With an empty search `sync_session_highlight` (on opening and on every query
  change) puts the highlight on the second row when the first is the session the main
  window shows and there is another, else on the first; it sets `palette_ui.highlight`, which
  the next `render_palette` applies after the frame, as the theme list's is. Any other
  scope or a non-empty search clears a `palette_ui.highlight` not drawn yet, so a highlight
  meant for the empty session scope never lands on another scope's rows. Rows are built
  and filtered once per frame in `render_palette` (`scoped_groups`) and their targets kept in
  `palette_ui.rows`, which Tab (`highlighted_target`), Enter and the theme preview read. The
  footer shows one line, the first that applies: the Enter/Tab hint (`palette-key-hint`, an
  available command with optional input highlighted), the scope's empty-state line
  (`palette-empty`, `empty_line`), the prefix line in the session scope with an empty search
  (`palette-scope-hint`). Tab does nothing on a session row.
- **Search** (`src/search.rs`): one frizbee-based fuzzy matcher for every search box. Every
  query word must match within one field (its characters in order, gaps allowed);
  different words may match different fields, and a match in a secondary field
  (provider, path, description) counts half (`rank_tiered`).
- **Smooth scroll** (`src/ui/smooth_scroll.rs`): window-wide easing of mouse-wheel notches.

## Theme and palette

Design: the archived `desktop-themes` change
(`openspec/changes/archive/2026-11-27-desktop-themes/design.md`); accepted behaviour:
`openspec/specs/desktop-themes/spec.md`.

- `src/theme/mod.rs` applies QueryMT design tokens to the gpui-component theme and keeps a
  `Palette` global for app colours the component theme has no slot for (status tones,
  accent tints). `Palette` carries its `ThemeId`, so syntax colours come with it. The
  transcript reads the palette once per frame and passes it down, so the quick panel can
  substitute its HUD palette (`src/quick/hud.rs`).
- `src/theme/catalogue.rs`: `ThemeId` indexes the offered themes, the two built-in
  QueryMT themes plus the bundled kit theme files (`assets/themes/kit/`, and twelve themes
  in five files converted from Zed themes in `assets/themes/extra/` by `convert_zed.py`:
  Zed's built-ins, Kanagawa and Rosé Pine), each resolved once into a `Palette`, a
  `HighlightTheme` (`ThemeId::syntax`) and `ThemeFonts` (`ThemeId::fonts`). Where a
  theme's card equals its surface (Zed themes draw buttons as ghosts), `palette_of` steps
  the card up to the theme's hover colour so the composer's buttons show.
- Fixed desktop greys and white overlays belong to the built-in themes only
  (`Palette::builtin`). For other themes the `kit` helpers (`subtle`, `flat_fill`,
  `field_focus_border`, `row_icon_button`) and the Inbox tones use the theme's own colours;
  `Palette::lift` gives a translucent fill that paints exactly a token over the page and
  the same step over a card.
- `kit::overlay_fill(p)` is the fill of a box that floats over, or replaces part of, the
  conversation (the waiting-messages list, the MCP notice, the read-only bar, a table's copy
  chip): `p.surface` when `p.overlay_shadow()` (every opaque palette), the see-through
  `p.popover` over the quick panel's material, where such a box also draws no shadow. Use
  it, with `overlay_shadow()` gating any shadow, instead of `p.surface` for new floating
  boxes the compact pane can show.
- `src/theme/accent.rs`: `Appearance { theme, accent }` is what `apply` takes. `Accent` is
  the theme's own (`Accent::Theme`, saved as an empty `prefs.accent`) or a `Preset` (the
  Svelte app's set); `Accent::apply_to` lays a preset over the theme's palette and keeps the
  label on it readable (WCAG `contrast` against `MIN_LABEL_CONTRAST`, else black or white).
  `ThemeId::resolve` falls back to the built-in theme when the saved key is empty, unknown
  or of the other appearance.
- `src/theme/tests.rs` holds the theme and typography tests (excluded from the knowledge
  index for size).

## Typography

`src/theme/fonts.rs` resolves, `src/ui/text_settings.rs` is the Text card in
Settings > Appearance (font pickers, size inputs, presets).

- **Precedence.** Four fields, each the user's setting
  (`Prefs::ui_font_family/ui_font_size/mono_font_family/mono_font_size`), else the theme
  file's (`font.*`, `mono_font.*`, kept on the catalogue entry as `ThemeId::fonts()`), else
  the default (IBM Plex Sans 16, IBM Plex Mono 13).
  `theme::apply_with(appearance, &FontPrefs, cx)` resolves them and writes the kit theme;
  `theme::apply` is the same with no user choices.
- **Limits.** Sizes are clamped by `clamp_size` (`UI_SIZE_RANGE` 10-32,
  `MONO_SIZE_RANGE` 8-32); non-finite values are ignored.
- **Installed families only.** GPUI panics when it lays out text in a family that is not
  installed, so a non-bundled family is checked against `FontCatalog` (installed families,
  listed once with `all_font_names`; monospace ones found in the background by comparing
  the advance of `i` and `W`) and skipped, with a `warn!`, on a miss. On wasm only the
  bundled families are offered.
- **Everything follows the interface size**, like zoom in a browser. The interface size is
  the window's rem (`Root` sets it from `Theme::font_size`); 16 is normal. Every size is
  written in design pixels at 16 with `kit::rpx`, or `kit::ui_px(cx, ..)` where a `Pixels`
  is needed (sums with measured sizes, shadows, window sizes). A width that is saved (the
  sidebar, the turn changes panel) is in design pixels too. Plain `px` is for what keeps
  its size: one-pixel lines, the window's frame, the system's window buttons, and values
  that were measured. `sizes_follow_the_interface_size` in `src/source_budget_tests.rs`
  fails on any other (`PLAIN_PIXELS` lists the exceptions), and `src/ui/scale_tests.rs`
  paints pages and dialogs at one size and, in a window half as large again, at half as
  much again, and compares every box.
- **What the kit draws in fixed pixels** is set from our side: `theme::apply_with` scales
  its corners, notifications and scrollbars (`scale_scrollbars`), `src/ui/switch.rs` is our
  own switch, `kit::input`, `kit::small_input` and `kit::textarea` add the padding,
  `kit::dialog` the width and padding. Use these, not the kit's own.
- **Code size.** A setting of its own, meant at interface size 16: code grows with the
  interface. Code text is sized with `kit::mono_px(cx, px)`: the design px times
  `kit::mono_scale` (code size / 13, times the interface's scale). `Theme::mono_font_size`
  stays the size as chosen, since the kit's diff viewer multiplies it by the rem itself.
  Inline code sets no size, so the library keeps it at 0.875 of the text around it.
- **The size changes while the app runs.** Lists that keep measured rows compare the rem
  and call `ListState::remeasure`, which keeps the reader's place (`Transcript::sync`,
  `VirtualSide::sync`, `SessionList::sync`, the log view). A page that scrolls as a whole
  grows around what is at its top, or around the size setting while that is on screen
  (`PagePlace`). Ctrl/Cmd with plus and minus
  (`EnlargeInterface`, `ShrinkInterface`; not on the web, where the browser zooms) change
  the setting by `SIZE_STEP`. They are app-wide actions (`text_settings::on_size_keys`), so
  they work in the quick panel and in a dialog; the main window handles them itself where
  it has the keyboard, to update the size input.
- **Little room.** A larger interface leaves a window less room, as if it were smaller. The
  sidebar is then its rail (`SideUi::folded`, `MIN_PAGE_W`) and scrolls, a dialog larger
  than the window scrolls (`QmtApp::placed`), a menu moves inside the window and scrolls
  (`kit::hung`, above the normal size only, or at every size with `inside`), the composer's toolbar and an agent's row wrap, the settings tabs go above
  the page, and the turn changes take the whole page (`LEAST_CHAT_W`). The rows of a session's
  right-click menu scroll inside its frame (`render_side_menu`), the share-models dialog
  shortens its list only, the workspace suggestions go above the field when they do not fit
  below it (`WorkspaceField::room`) and the Profile and Target menus narrow to the window
  (`OptionSelect::room_w`). An event of the log view puts its preview, chips and status on a
  second line when the preview would get less than `PREVIEW_W`; the list measures its rows.
- **Tool cards share one code size**, `session_view::CODE_PX` (13 design px, the theme's
  own code size), for every card's text and the edit card's file header. The kit's diff
  viewer sizes its code from the window's rem (`rem * mono_font_size / 16`), which is the
  same size, and `card_height` measures with that rem. With the
  edit card's wrap toggle on, `card_height` counts the rows each line wraps to
  (`section_layout` keeps the text of every row shown; the lines are shaped at the card's
  text width, the taller side of a pair in split), so a short diff stays short.
- **Selecting text in a card.** `src/ui/selectable.rs`: a card's body is one `block`, one
  participant of the window's text selection (as the kit's markdown view is), and every
  `selectable::text`/`styled` laid out inside it is one of its runs, read in the order it is
  drawn (rows from the top, then left to right). A drag selects across lines and parts of a
  card; copy joins the parts with a line break between rows and a space across a gap. No
  numbering, no per-card state on the pane. Outside a block such a text is plain styled
  text. The kit numbers its markdown views by paint order, which the app cannot join, so
  a selection over a message and a card copies the card after the message.
- `RenderCtx` carries the scale and the rem and hashes both, so a size change invalidates
  the row cache. Compact density keeps the system font (`kit::SYSTEM_UI`).

## Files

| File | Purpose |
|------|---------|
| `../src/ui/mod.rs` | `QmtApp` root view (the shell and its sub-states, composed in `QmtApp::new`), `Page`, `open_main_window` (returns a task); test-only hooks for the film harness (`show_page_for_test`); sidebar entries are findable by label through `.test_support()`. |
| `../src/ui/test_window.rs` | Test-only synchronous window fixtures (`open`, `ready`) used where `gpui_kit::open_window` would need a turn of the loop. `fit` gives the main window an interface size and a size, `settle` draws until its layout rests, `scroll` scrolls at a point. |
| `../src/ui/text_settings.rs` | Settings > Appearance > Text: font pickers, size inputs, presets. |
| `../src/theme/mod.rs` | Design tokens on the kit theme, the `Palette` global, `apply`/`apply_with`. |
| `../src/theme/catalogue.rs` | `ThemeId`: built-in and bundled themes, each resolved to palette, syntax and fonts. |
| `../src/theme/accent.rs` | Accent presets, `Accent`, `Appearance`, the accent-over-theme rule. |
| `../src/theme/fonts.rs` | Font precedence, size clamps, installed / monospace family catalogue. |
| `../src/ui/session_pane.rs` | `SessionPane` and its groups `ComposerState`, `ChromeState` and `ItemsState`: one session in a surface, at a density, with same-pane reference navigation and Back; an automatic reconnect of a detached remote session when its window becomes active. |
| `../src/ui/session_view.rs` | The session page's module root: the shared constants (`CODE_PX`, `CHAT_MAX`, the dock sizes), the module declarations and the imports the parts share. |
| `../src/ui/session_view/render_ctx.rs` | `Density` and `RenderCtx`: what a frame's rows are built from, and the row signatures. |
| `../src/ui/session_view/transcript.rs` | The virtualized transcript list: `Transcript`, row building, the rows of the pending requests and the scroll probe. |
| `../src/ui/session_view/items.rs` | Item rendering: user messages, agent messages, commands, compaction, failures, attachments, front matter, the turn's diff pill (wrapped in the test-only id `turn-diff-pill` so a film scene can click it). |
| `../src/ui/session_view/tools.rs` | Tool rows and cards (`render_tool`, `tool_card_frame`, `dock_fill`), with the skill and delegation cards in `tools/skill.rs` and `tools/delegation.rs`. |
| `../src/ui/session_view/work.rs` | Work groups and reasoning: `WorkPlan`, `render_work`, `render_block`, `work_header`. |
| `../src/ui/session_view/chrome.rs` | The title-bar chrome (`session_chrome`: title group with the machine of a remote session, details panel with its peer ID (`remote_machine`), actions menu, plan; the delegates button and the model button are findable by id, `open-delegates` and `s-model`), the MCP and reconnect notices, run labels. |
| `../src/ui/session_view/composer.rs` | The composer and its options panel, sending, the split send button and its delivery keys, the usage ring; the Options button's wrapper has the test-only id `composer-options-wrap`. |
| `../src/ui/session_view/body.rs` | `render_session`: the page, its dock (activity bar, waiting messages without their agent-message header, with Copy for queued and accepted text, Remove for queued ones and, when the agent withdraws steering, for accepted steering, the pending quotes, scroll-to-latest) and the floating bottom area. |
| `../src/ui/session_view/drafts.rs` | The composer shows and keeps the draft of its session (`sync_draft`, `keep_draft`, `clear_draft`), and the draft of the chat not started yet. |
| `../src/store/drafts.rs` | `Draft` (text, attachments) per session in `AgentsStore`. |
| `../src/ui/session_view/quotes.rs` | Quoting into the pane (`SessionPane::quote`), the dock's quote count and the pending-quotes list with each quote's comment input. |
| `../src/store/quotes.rs` | Pending quotes per session in `AgentsStore`. |
| `../src/session/quotes.rs` | `PendingQuote` and `compose_prompt`, the text a prompt with quotes is sent as. |
| `../src/ui/session_view/tool_cards.rs` | Tool argument and result cards (the generic card `tool_card`, the acceptance and question cards), the shell card, ANSI colour mapping, and the `/worktree` reply cards (`reply_card`); their text is `selectable`. |
| `../src/ui/session_view/tool_cards/worktree_gc.rs` | The `/worktree gc` report card (`gc_card`): headline, collapsible sections (`section_open`), rows, the note. A child module of `tool_cards.rs`. |
| `../src/ui/diff_view.rs` | `DiffView`: the kit diff viewer over a `TurnPatch` (files, headers, highlighter and size limits, layout, theme), the edit card's fitted and wrapped height; `SessionPane::sync_diff_cards`. |
| `../src/ui/switch.rs` | `Switch` (`kit::switch`): the kit's switch in the interface's unit. |
| `../src/ui/scale_tests.rs` | Pages and dialogs at two interface sizes, box by box. |
| `../src/ui/selectable.rs` | Selectable card text: `block` (one selection participant per card) and the `text`/`styled` runs inside it. |
| `../src/ui/turn_diff.rs` | The turn changes panel: frame, resize separator (`separator`, shared with the sidebar), header (counts, layout toggle, fold all, close), `TurnDiffView`; its viewer is at the code size (`CODE_PX`). |
| `../src/session/patch.rs` | `TurnPatch`: patch text per changed file (`diffy`), anchors, unanchored marker, composition of successive edits. |
| `../src/ui/sidebar.rs` | Session tabs in the sidebar: order, drag, context menu (including **Edit title** for supported local sessions), attention dots, the mark of a fork or worktree session (`child_mark`, shared with the Sessions page), the machine of a remote session next to its workspace (`place`); its width (`sync_sidebar_width` once per frame, `max_sidebar_width` keeps room for the chat and an open turn diff, the saved width stays), changed with the separator (double click: default) or Cmd/Ctrl+Shift+B; an open-session row is findable by `open-session|<session id>` in test builds (the film harness). |
| `../src/ui/sessions/state.rs` | `SessionsUi`: the Sessions page state (search, filters, groups, list, delete confirmation); `sessions/regions.rs` is `render_sessions` by region. |
| `../src/ui/settings/state.rs` | `SettingsUi`: the Settings page state; `settings/providers.rs` is the Providers section by card and region. |
| `../src/ui/agents/state.rs` | `AgentsUi` and `AgentDialog`; `agents/row.rs` is one agent row, `agents/details.rs` the details sheet, and `agents.rs` the page and the modal overlays. |
| `../src/ui/mesh/state.rs` | `MeshUi`: the Mesh page and dialogs state (`confirm_open`, `close_confirm`, `has_overlay`). |
| `../src/ui/mesh_join/cards.rs` | The Join dialog's card per stage (`JoinView`, restart question, steps, form with preview); its buttons are kit buttons found by their own ids (`join-submit`, `join-restart-ok`, ...). |
| `../src/ui/start/state.rs` | `StartUi`: the Start page state, with the nested `OptionSelect`; `start/regions.rs` is `render_start` by region (`StartView`). |
| `../src/ui/start.rs` | Start page composer and launch (`start_model`: the launch mode's model); opening the model picker (not for a session whose mode change is unconfirmed); the shared composer `+` menu (`add_menu`; its trigger is findable by id). |
| `../src/ui/inbox.rs` | Permission and elicitation cards (Inbox page and inline), an elicitation's "Copy question" button, the stepped question card (`step_bar`, `RequestCards::steps`; `inbox_step_for_test` for the film harness); a permission's command summary fill (`summary_fill`). Its card tests are in `inbox/stepper_tests.rs`. |
| `../src/ui/segment_bar.rs` | The segmented progress bar (one capsule cut into sections, rounded at its two ends) shared by the quick panel's session bars and the stepped question card. |
| `../src/store/request_help.rs` | `request_text`: an elicitation as plain text (title, detail, fields with what they take, options; a detail or description repeating already-shown text is left out), what its card's Copy puts on the clipboard. |
| `../src/ui/model_picker.rs` | Shared model picker: "Recent", the sources, search by match quality, the highlight (kept on its model, revealed when it returns), reasoning effort. |
| `../src/ui/model_picker/rows.rs` | The picker's groups and rows: `matches`, `recent_rows`, `groups`, `rows`, `model_row` (a listbox option named by the model's label, found by `role:listboxoption label:"..."`; a recipe row in `recipes.rs` the same by its title), the sticky heading, `pinned_list`. A Recent recipe row stands for the group's `row_entry`, as in its source, not for the variant picked when it became recent. |
| `../src/ui/model_picker/details.rs` | "About this recipe" in place of the list: the document's facts, copying it and "Remove". |
| `../src/ui/model_picker/options.rs` | The options of a recipe on its row: the button, the menu and its keys, using or marking an option. |
| `../src/ui/model_picker/search.rs` | The picker's search line (its input is labelled `Search models`) and the listing errors under it. |
| `../src/ui/model_picker/card.rs` | The main window's dialog (title, effort line, what Enter does) and the quick panel's sheet. |
| `../src/ui/model_picker/column.rs` | The dialog's column of sources: its lines and counts, choosing one, narrowing a search. |
| `../src/ui/mesh_sharing.rs` | The Sharing page's shared row helpers and constants; its parts are the modules below. |
| `../src/ui/mesh_sharing/state.rs` | `SharingPage` (drafts, busy writes, errors, the open machine) and the writes it starts. |
| `../src/ui/mesh_sharing/machines.rs` | The machine list rows and the machine dialog. |
| `../src/ui/mesh_sharing/providers.rs` | The outgoing editor: capability rows, the provider list and its rows (the save button is findable by id). |
| `../src/ui/mesh_sharing/models_modal.rs` | The share-models dialog of one provider (its model rows are findable by id). |
| `../src/ui/mesh_sharing/quota.rs` | The limit lines, the limit editor and the saved limits that do not apply now. |
| `../src/ui/mode_follow_tests.rs` | Tests: a session's model follows its mode (change `gpui-mode-models`): the mode's model, a mode without one, round trips (also before a model change is confirmed), quick and failed mode changes, a mode change reported by the agent, a pick during a mode change (busy) and one during a running turn. |
| `../src/ui/keys.rs` | Key bindings (shared with the quick panel's root), `on_shortcuts`, the sidebar-session shortcuts and the composer's `AlternateSend`. |
| `../src/ui/keys/palette.rs` | The palette (session, command and slash scopes): `PaletteUi` (its state), `PaletteTarget`, `Scope`, the groups and rows, theme preview, and its overlay. |
| `../src/ui/mcp_composer.rs` | `McpHost`, the `+` menu's MCP section and the composer's MCP servers button (findable by id). |
| `../src/ui/mcp_servers.rs` | MCP server picker (a row is a listbox option named by the server, `role:listboxoption label:docs`; its Done button is findable by id), the question about a change that removes another app's servers, add/edit dialog, saved-server rows. |
| `../src/ui/session_tools.rs` | A session's tools dialog (`querymt/session/tools`). |
| `../src/ui/connectors.rs` | Settings → Connectors: saved MCP servers and the agent's OAuth connectors. |
| `../src/ui/nav.rs` | `Route` and its URL paths, `initial_route` (URL, or `QMT_SESSION` / `--page` / `QMT_PAGE`), back/forward `History`, browser history, F5 refresh; `Nav::shown` (sessions shown, latest first). |
| `../src/ui/kit.rs` | Small shared presentational helpers, including `overlay_fill`, `radius` (the theme's corner radius) and `shortcut_label` (a shortcut hint read from the keymap). |
| `../src/ui/md.rs` | Transcript Markdown: styling, code/table/Mermaid cards (a table's copy chip on `overlay_fill`), verified session links and glances, `Kept` (and its find highlights). |
| `../src/ui/find.rs` | Find in session: matcher, searchable text, `FindIndex`, and the find bar on `SessionPane`. |
| `../src/ui/mermaid.rs` | Mermaid layout cache, `DiagramElement` (fit, zoom, pan), viewport maths, palette look; `mermaid/paint.rs` and `svg.rs` paint limu scenes with GPUI. |

Related: [quick-panel.md](quick-panel.md) for the compact surface,
[mcp-servers.md](mcp-servers.md) for MCP servers in the composer and settings.
