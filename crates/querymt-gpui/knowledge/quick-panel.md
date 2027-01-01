---
id: gpui-quick-panel
title: Quick panel
description: The native-only floating HUD chat - QuickHost state and lifetime, window kinds per platform, global shortcut backends, single instance and --quick, tray, chrome/material per desktop, the edge light and its renderers.
tags: quick panel, hud, floating window, hotkey, global shortcut, tray, single instance, socket, material, blur, glass, edge light, activity, animation, wayland, macos, windows, x11
knowledge_paths: ["crates/querymt-gpui/src/quick/**"]
knowledge_sources: ["crates/querymt-gpui/src/quick/mod.rs", "crates/querymt-gpui/src/quick/panel.rs", "crates/querymt-gpui/src/quick/hotkey.rs", "crates/querymt-gpui/src/quick/instance.rs", "crates/querymt-gpui/src/quick/edge.rs", "crates/querymt-gpui/src/quick/activity.rs"]
---

# Quick panel

A small floating chat opened from any application by a global shortcut (Option+Space on
macOS, Ctrl+Alt+Space elsewhere), off by default (`Prefs.quick.enabled`). Everything in
`src/quick/` is `#[cfg(not(target_family = "wasm"))]`. Design:
`openspec/changes/add-quick-session-panel/design.md` (D7–D18); behaviour: spec `quick-panel`
(still a delta spec in `openspec/changes/add-quick-session-panel/specs/`, not yet in
`openspec/specs/`).

## State and lifetime

- `QuickHost` (`src/quick/mod.rs`, a GPUI global) outlives every window. It owns the
  `Entity<AgentsStore>` (so the store outlives the main window), `QuickState`, the open
  panel if any, the main window handle while known, and the hotkey/tray/socket channel.
- `QuickState { session, draft, picks, hidden_at }`: the strong `Entity<OpenSession>` keeps
  the conversation open while the panel is hidden. `RELEASE_AFTER` (15 min) after a dismiss
  it is released and the next opening starts a new quick chat. `draft` is the text of the
  quick chat that has not started; a session's draft is the store's (see [ui.md](ui.md),
  "Drafts"), so it is still there after the release and shows in the main window.
- Every opening builds a **new window and a new `SessionPane`** (Compact density) from
  `QuickState`; closing writes the session and draft back. Text inputs belong to a window,
  so panes are not reused across windows.
- **Windows open asynchronously** (gpui-kit 1.0, change design D4/D5). `panel::open_window`
  returns a task; `QuickHost::show` keeps it in `opening_panel` (`PanelOpening`: the task,
  the `Resume` it opens with, `cancelled`, `reopen`, `expired`) and `panel_opened` takes the window
  when it resolves. While it opens, the session and draft are held by the opening, not by
  `state`; `show` is a no-op, and `toggle`/`hide` cancel it (the resume goes back to the
  state at once and the window that still comes up is closed in `panel_opened`, because a
  window request already made can still complete). Showing again while a cancelled opening is
  on its way takes it back, or, when the resume had expired (`release_if_due`), marks it
  `reopen` so a fresh opening starts after it resolves. The expiry is remembered on the
  opening (`expired`): the release timer sets it when it releases the state while a cancelled
  opening is still on its way, so a later `show` does not take back a window that holds the
  already released session and draft even though the state no longer shows the expiry. A
  failed opening warns and returns the
  resume. A panel that closed before the host listened for `Closed` is detected
  (`QuickPanel::is_closed`, `kept`) and its session and draft returned (`return_resume`);
  `live_panel` likewise forgets a window that went away unheard. `first_to_open` tries each
  window kind in order and returns the first success or the last error.
- **The main window** is reopened the same way: `with_main(request, cx)` runs a
  `MainRequest` now when the window is open, otherwise queues it in `after_main` and starts
  one `opening_main` task; `main_opened` runs the queued requests in order, or warns and
  drops them. `show_main`, `open_in_main` and the link handling go through it.
  `open_in_main` takes `from` (a `HandoffFrom`: the asking panel's entity id with the
  session and the composer's text when it asked) and closes only that panel, and only while it
  still shows those (`HandoffFrom::matches`), so a panel opened, or a draft typed or session
  picked in it, while the main window was reopening stays. At startup `QuickHost::install`
  runs once the main window exists (`open_at_startup` in `main.rs`); `--quick` installs it
  with no main window.
- `Picks { cwd, reasoning, mode }` are the panel's own. `Picks` holds no model: the
  model of the next quick chat is the mode's model, `launch_model(agent, mode_now)`, which
  the bar's label, the launch and the picker's chosen row all read. A pick before the first
  prompt calls `choose_launch_model(agent, mode_now, key)`, so it is the mode's model for the
  Start page too. Shift+click on the model (`quick-model` in the bar, `quick-run-model` in a
  conversation's header) is `QuickPanel::swap_model`, which never opens the picker: it takes
  the first of `recent_models(agent)` (the agent's recent picks, from every surface) that is
  not the current model. Before the first prompt that is a launch pick
  (`choose_launch_model` for `mode_now`); in a conversation it is a session pick
  (`set_session_option`, so the next Shift+click swaps back), and nothing happens while the
  session's `model` change or its mode change is pending
  (`AgentsStore::mode_change_pending`). Without another recent model it does nothing. A
  plain click on a conversation's model (`open_model_picker`) is ignored the same way while
  its mode change is unconfirmed. Quick chats launch locally on the primary agent, with
  no MCP servers (`LaunchRequest.mcp` is empty); once the chat is open, its compact pane's
  `+` menu attaches servers like any session ([mcp-servers.md](mcp-servers.md)).
- "Open in main window" (Cmd/Ctrl+Enter) navigates the main pane to the same
  `SessionRef`; the store's hub returns the same `OpenSession`, so nothing reloads.

## Windows per platform

`src/quick/panel.rs` picks the window kind: `PopUp` on macOS and Windows; on Wayland a
`LayerShell` surface where the compositor offers it, else `Normal` (GNOME); `Floating` on X11
(override-redirect `PopUp` windows get no keyboard focus there). Dismissal is on
deactivation, Esc (captured before the composer; it first closes the command list, an open
sheet or the session pane's open list or popover, such as the pending quotes) or the shortcut. The window grows with
the conversation (bottom edge fixed on macOS via AppKit; top-left fixed on Windows/X11)
and can be dragged; its position is remembered per display in `Prefs.quick.positions`.
Its sizes are design pixels at the normal interface size (`kit::ui_px`): the window is as
much larger or smaller as the interface, at most as wide as the display (`width_on`), and
follows a change of the size while a conversation is shown (`QuickPanel::scale`), which
otherwise never shrinks it.

## Shortcut, instance, tray

- `src/quick/hotkey.rs`: `Hotkey::{Native, Portal, Unavailable}`. `global-hotkey` on
  macOS, Windows and X11; the GlobalShortcuts portal on Wayland. Presses go through one
  bounded channel to a foreground loop. A new shortcut is registered before the old one is
  dropped, so a taken shortcut leaves the previous one working. The shortcut opens the
  panel while its keys are still held, and their auto-repeat reaches the panel as key
  presses (on Windows Ctrl+Alt is AltGr, so Ctrl+Alt+Space would type spaces). The panel's
  `capture_key_down` swallows them: `is_shortcut(keystroke, shortcut)` compares modifiers
  and key regardless of spelling, against `held_shortcut(status, saved)`, the registered
  shortcut when one is active (a rejected change leaves the old one registered) and the
  saved preference otherwise.
- `src/quick/instance.rs`: one instance per user on a local socket. A later start sends
  `Command::Quick` (`--quick`) or `Command::Show` and exits.
  **Invite links**: a launch with a positional `qmt://mesh/join/…` argument (`CliArgs::link`)
  sends `Command::Join(link)` (wire `join <url>`, one line) whether or not the panel is on, and
  exits when an instance took it; the instance listens whenever the host runs, not only with
  the panel enabled. The listener turns it into `Signal::Join`, and `QuickHost::open_link`
  brings the main window forward (reopening it) and calls `AgentsStore::open_join`, which
  only fills the Join dialog in: nothing is joined or restarted until `Join` is pressed. With
  no instance running the launch keeps its link in `quick/links.rs` until the host exists
  (`links::submit` / `attach`); a link that finds the bounded signal queue full is kept there
  too (`send_or_hold`, after the links already waiting, so they keep their order; one
  forwarded over the instance socket goes through `LinkQueue::forward`), and
  `QuickHost::on_signal` moves the kept links into the queue (`links::refill`) after each
  signal it takes, behind the signals already queued, so none is dropped, none jumps ahead
  of an older link, and the UI thread never blocks. The
  waiting links live in one `LinkQueue` value (`links::LINKS` for the app); tests make their
  own, so they never share it. With no
  agent connected yet the store queues it in `waiting_links` until one is; the dialog then
  takes one at a time (the first fills it, the next waits in it as its next link, the rest
  stay queued until that one is used or declined). macOS delivers links to the running process, not argv:
  `Application::on_open_urls` feeds the same `links::submit`. Logs show `links::redacted`
  (scheme and path prefix, no token). An unknown `qmt://` link opens the dialog with its
  text and the reason, and is never passed to an agent. OS registration of the scheme lives in
  the packaging (`scripts/package/macos.sh` `CFBundleURLTypes`, the `.desktop` file's
  `x-scheme-handler/qmt`, `packaging/windows/installer.nsi` `Software\Classes\qmt`).
- `src/quick/tray.rs`: Open QueryMT, Quick panel, Quit (ksni on Linux, no GTK). With the
  panel enabled the app uses `QuitMode::Explicit`, so closing the main window does not quit.
  On Linux a tray activation token is passed to `xdg_activation_v1` so the compositor
  lets the window take focus.
- `src/quick/wayland.rs`: Wayland requests GPUI does not make, sent on the `wl_surface` GPUI
  lends through raw window handles. `offset(window, dy)` sends `wl_surface.offset` with the
  next resize commit: a toplevel has no position of its own, so this is how the panel
  says which way it grows (Mutter applies it in `finish_move_resize`). Used by
  `chrome/linux.rs`.

## Look and motion

- `src/quick/hud.rs`: the panel's own HUD palette (`hud_palette(user, glass)`): the app's
  light or dark appearance in tokens of its own, with the user's accent and syntax theme;
  see-through over a material. Replaces the `Palette` global inside the pane.
- `src/quick/chrome/`: the desktop's own material behind GPUI's view: AppKit
  visual-effect or Liquid Glass on macOS (a sibling view below GPUI's, never a subview),
  Mica/blur on Windows, compositor blur on KDE Wayland, opaque elsewhere. `Chrome`
  describes the installed material for the render code: `glass` (see-through surfaces, the
  pane's main switch), plus `radius`, `tint`, `rimmed`, `native_motion`, `white_through`
  and the root colours from `surfaces`. The window's `Root` must stay transparent or it
  covers the material.
- **The bar of a new quick chat** (D19, `render_empty` in `panel.rs`): a column. The input
  (`quick-composer`, 26 px lines, the kit's `xsmall` size so it adds no padding) has the full
  width, the launch spinner at its trailing end; under it is one row of labels, 12 px text
  set once on the row, whose first label's text starts where the prompt's text does. The
  kit's `Textarea` insets its lines by `Size::XSmall.input_px()` (4 px, `BAR_TEXT_INSET`)
  even without its appearance, so the row is pulled out by the items' 6 px padding less
  those 4 px. The labels are the agent (only when several are configured), `quick-folder`,
  `quick-mode` (a 6 px `mode_tone` dot and the name; the name keeps the selector
  `quick-mode:{label}`; the label is as wide as the widest mode's name, the other names
  laid out at zero height beside it, so cycling the mode moves nothing after it),
  `quick-model` (name and a 10 px chevron),
  `quick-reasoning` (`Brain` and the effort, also at `auto`), and `quick-picker-toggle` at
  the trailing end. Items are 22 px, `p.muted` text and `p.dim` glyphs, no fill at rest,
  `p.chip` and `p.text` on hover, with caps of 90 (agent), 160 (folder) and 220 px (model).
  Each is a button that occludes, so it is not a drag area; the gaps between them are.
  Click on the mode moves to the next one (Shift: the previous), on the reasoning to the
  next effort; the folder and the model open their choosers. Changing the mode while the
  model sheet is open for the next quick chat (no session yet) retargets the picker to
  `Target::Launch` with the new `mode_now`, so the row shown as chosen and the mode a pick is
  saved under are the new mode's. `BAR_HEIGHT` is 64: 8 px above
  the input, 26, a 2 px gap, 22, 6 px below (the root's 1 px border counts in the 8 and 6).
  A long prompt wraps at the full width and the bar grows through `bar_h`; nothing stacks
  and the input's height is not measured. The input grows by a 26 px line until
  `bar_max_lines(display, scale, error)` (`panel.rs`), then scrolls: as many lines as fit
  under the window's cap (the lesser of `MAX_HEIGHT` and 70 % of the display), less the root's border
  and, while an error shows above the bar, `ERROR_ROOM`. `render` passes it to
  `SessionPane::set_composer_bar(bar, max_lines, cx)`, which sets `composer.rest_lines` and
  `composer.max_lines` of the pane's `ComposerState` (see [ui.md](ui.md)); a conversation's
  composer keeps the density's own limit (6 compact). Without that the bar would stop at the composer's six
  lines and the window with it, however long the prompt.
- **Corner radii** are three, so every shape reads as concentric with the panel's 20 px
  (`chrome::RADIUS`): the panel itself; `Density::HUD_SURFACE_RADIUS` (12 = 20 less the 8 px
  inset of the list's rows) for what sits on the panel (the list's rows and cards, the
  conversation's composer, the user's message bubble); and `Density::HUD_CONTROL_RADIUS` (8)
  for controls and chips (header buttons, the bar's labels, `composer-mode`, tool chips).
  Fully rounded is for bars, dots and the `+` only. The main window's composer (18), bubble
  (14) and tool rows (8) keep their own values (`Density::composer_radius`,
  `bubble_radius`, `chip_radius`). The model and folder sheets are the shared pickers and
  keep theirs.
- **A conversation shows what it runs with and has no controls for it** (D20). The header
  (`run_text` in `panel.rs`, data from `SessionPane::run_labels`) has `quick-run-model`, a
  `·` and `quick-run-effort` between the drag area and the context meter (the same 18 px
  ring and auto-compact notch as the main window, with its tooltip): `text_xs` muted
  text, no fill or chevron at rest, the bar's label hover, 60 % and inert while a change is
  pending. Click on the model opens the sheet, on the effort moves to the next one; the
  effort is absent when the agent has no reasoning option. The effort's box is as wide as
  the widest effort name (`RunLabels.efforts`, the others at zero height): the group is
  anchored on its right, so a box as wide as its text moves the model. The compact pill
  has 6 px above and below its one row, so everything in it is on the pill's centre line
  (the main window's composer keeps 4 above, 8 below). The compact composer is plus,
  input, `composer-mode`, send: the mode is its name in a box as wide as the widest mode
  name (`SessionPane::mode_name`, the other names at zero height), keeping the selector
  `composer-mode:{label}`; Click/Shift+click or Tab/Shift+Tab change it. With modes the
  pill has a 1 px outline all round in `mode_tone` at `MODE_OUTLINE_STRENGTH` (`composer-outline`,
  replaces the white top highlight; without modes the highlight stays). There are no model or
  mode chips. The model sheet (`PickerFrame::Sheet`) is the search field and the list only:
  Tab and Shift+Tab in the search field jump from source to source (the mode changes with Tab
  only while the keyboard is in the bar or the composer); it has
  no title, reasoning footer, close button or Done; the reasoning effort changes by
  Cmd/Ctrl+T or the header. A new Quick Chat launches locally, so its picker shows
  the primary agent's applicable mesh usage regardless of the Start page destination.
  Recipes appear in the model sheet like in the main window's picker (the same sources, recipe
  rows with their download state, Enter to use or download, a pasted reference's preview). A recipe
  and its variants are one row, with the same menu of
  options on the row as in the main window. The sheet has no recipe details: `is_dialog` is only set by `PickerFrame::Card`, so
  Cmd/Ctrl+I does nothing there. See the model picker section of `ui.md` for the store fields
  (`RecipeState`, `PendingPick`, `RecipeInfo` with `provider_type`, `support`, `pin`;
  `Model::takes_recipes`) and the picker states (`RecipeUi`: `preview`, `details`, `trust`).
  The pin confirmation (`TrustPin`: "Trust and continue" / "Cancel" for a pinned provider build
  the agent cannot trust without asking) is available in the model sheet too, in place of the
  list; Up/Down choose the button ("Cancel" first) and Enter activates it; Escape leaves it
  before it closes the sheet.
- **Edge light** (D14): `activity.rs` turns what the shown session does into an
  `Activity` whose `phase` is a `Phase` (Running, Waiting, Error, Done, Idle; Done/Error
  are transitions only). It reads the current turn backwards from the end of the transcript
  up to the last user row or command row (`ItemKind::Command`), so an error or streamed
  output before a command row is not current. The command row starts the latest turn, so
  a command row in `CommandState::Failed` is itself a current error.
  `edge.rs` turns it into an `EdgeState`; `frame_at` is the definition of the motion and all
  constants live in `MOTION`. Renderers: `chrome/rim.rs` (Core Animation on macOS, driven
  by `edge_plan.rs`, no main-thread work between state changes) or the GPUI-drawn ring as
  the fallback. Renderers implement `EdgeLight`; a failing one is dropped for the ring.
  `activity.rs`, `edge.rs` and `edge_plan.rs` are pure and tested on every platform;
  `chrome/rim.rs` is macOS only.
- **Surfaces over a material** (change `quick-panel-glass-surfaces`): translucent fills
  compound, so a surface of the conversation is at most one layer. The activity dock (the
  activity bar, the waiting bubble, the scroll-to-latest pill, all through `halo_pill` and
  `dock_fill` in `session_view/tools.rs`) uses `p.chip` with a `p.border` hairline over a
  material, like the composer under it, and no glow (the open waiting bubble takes the plain
  hover fill, not `p.bg` blended); without a material it keeps `p.bg` and the halo shadows.
  Boxes that float over the conversation (waiting list, MCP notice, read-only bar, table
  copy chip in `md.rs`) fill with `kit::overlay_fill(p)` (`surface`, or `popover` when
  `!p.overlay_shadow()`); the only one with a shadow, the waiting list, draws it only when
  `p.overlay_shadow()`. An attached tool card paints one fill, its frame
  `tool_card_frame`; the blocks in it (`FadingScroll`, `flat_frame`, `flat_note`,
  `card_heading`, the flat code card, `code::card_fill(p, true)` is `None`) paint none. A
  permission request's command summary is one `chip` fill without border over a material
  (`inbox::summary_fill`; otherwise `p.bg` with a `p.border` border). The dock's text over
  `chip` is held to 4.5:1 by the `activity_text_over_a_white_window` test in `hud.rs`.
- **Keys**: Click blank space in a conversation to focus the panel for Home and End.
  With a sheet open, background clicks still leave keyboard focus with the picker.
  Cmd/Ctrl+P toggles the session list (`toggle_picker`, on the main window's
  `ToggleSessionSwitcher`, handled by the panel's root; no other key opens it, and
  Cmd/Ctrl+K is not bound). The list's button tooltips show that key. Cmd/Ctrl+1…8
  (`OpenSidebarSession`, `pick_nth`) show that session from anywhere in the panel: with the
  list open they count its rows as filtered, with it closed the unfiltered list, which is how
  it always opens (`set_sheet`, which every sheet change goes through, clears its search
  whenever the list closes or another sheet replaces it). A number with no such row does
  nothing and leaves an open sheet open. Showing a session (`pick`) closes any sheet (list,
  model picker, folder chooser) and puts the keyboard on the conversation.

## Testing

`src/quick/tests.rs` covers summoning, dismissing, quick chats, the session picker and the
hand-off to the main window, using GPUI's test context and clock (`advance_clock`). It also
covers the asynchronous openings: cancelling and taking back an opening, a reopen after the
resume expired (also when the release timer fires while a cancelled opening is on its way),
a failed opening returning the resume, a panel that closed before the host
listened, a hand-off leaving a replacement panel or a draft typed while the main window
reopens, and queued main-window requests keeping their order (`first_to_open` is tested
with fake kinds). It also
covers the mode's model in the panel: the bar's label following the quick chat's mode, a
pick becoming that mode's model (and leaving other modes alone) and a recent pick the main
window's picker lists, Shift+click on the model before the first prompt, in a conversation
and with no other recent model, and the model control staying busy (no swap, no picker)
while a mode change is pending. `the_open_model_picker_follows_a_mode_change` covers a mode
change with the picker open: the chosen row becomes the new mode's model and a pick is saved
for that mode. The keys are covered there too: Cmd/Ctrl+P opening and closing the list (from
a conversation and from a new quick chat's bar, with the keyboard on its search, and
alternating with Cmd/Ctrl+M), Cmd/Ctrl+K doing nothing, switching by number from a
conversation, a new quick chat or over a picker, the list opening unfiltered (also after
the model picker replaced it) and a number with no session.

The surfaces over a material are tested where they are drawn, each test named after its
`quick-panel` spec scenario (`// quick-panel / …`): the dock, tool card and code card fills
in `src/ui/session_view/render_ctx/tests.rs` (the old `compact_tests`), `overlay_fill` in `src/ui/kit.rs`,
`summary_fill` in `src/ui/inbox.rs` and the dock's text contrast in `src/quick/hud.rs`.

## Files

| File | Purpose |
|------|---------|
| `../src/quick/mod.rs` | `QuickHost`, `QuickState`, `Picks` (no model), show/hide/toggle with the asynchronous panel and main-window openings (`PanelOpening`, `with_main`), release timer, enable/disable. |
| `../src/quick/panel.rs` | The panel window: bar, conversation, the sessions' progress bars (`live_bar_element`, drawn with `ui::segment_bar`), session/model/folder pickers (sheets, `set_sheet`), the session list's keys (Cmd/Ctrl+P, Cmd/Ctrl+1…8), `swap_model`, sizing, `open_window` (a task) and `first_to_open`. |
| `../src/quick/hotkey.rs` | Global shortcut backends, shortcut recording, and recognizing the held shortcut (`is_shortcut`, `held_shortcut`). |
| `../src/quick/instance.rs` | Single instance socket, `--quick` and `qmt://` link forwarding. |
| `../src/quick/links.rs` | Links held until the host exists or while the signal queue is full, delivery as `Signal::Join`, token-free logging. |
| `../src/quick/tray.rs` | Tray icon (16 px artwork, `packaging/icons/tray.png`) and its menu. |
| `../src/quick/hud.rs` | The panel's own HUD palette, light or dark like the app, and its contrast tests (including the dock's text over `chip`). |
| `../src/quick/activity.rs` | Session activity tracker for the edge light. |
| `../src/quick/edge.rs` | Edge light motion model, outline and renderer trait. |
| `../src/quick/edge_plan.rs` | Keyframe plan for renderers that animate by themselves. |
| `../src/quick/chrome/mod.rs` | Platform material install and the `Chrome` flag. |
| `../src/quick/chrome/macos.rs` | AppKit material view placed below GPUI's view; a no-op when the view tree is unexpected. |
| `../src/quick/chrome/windows.rs` | Mica where the system has it, else acrylic-style blur. |
| `../src/quick/chrome/linux.rs` | Compositor blur on KDE Plasma Wayland (the only desktop reported as `glass`), else opaque. |
| `../src/quick/chrome/rim.rs` | macOS edge light as Core Animation layers, driven by an `edge_plan` `Plan`. |
| `../src/quick/wayland.rs` | Raw `wl_surface` requests GPUI does not make (`wl_surface.offset`). |

Related: [ui.md](ui.md) for `SessionPane` and density, [sessions.md](sessions.md) for
session lifetime.
