# Proposal

## Why

The quick panel is meant to read as glass: the desktop's material (Liquid Glass or the
visual-effect view on macOS, Mica/blur on Windows, compositor blur on KDE) shows through the
panel's surfaces. Several elements of the conversation the panel shows do not follow that and
read as heavy, near-opaque slabs on the material:

- The activity bar above the composer ("Running tool · …"), the waiting-messages bubble and
  the scroll-to-latest pill are filled with `surface`, which the HUD palette makes 86 %
  opaque on glass (`session_view.rs` `halo_pill`), right above a composer that is a faint
  `chip` pill.
- An expanded tool card paints the palette's `bg` (24 % black on glass) at every nesting
  level: the card, the scroll wrapper (`FadingScroll`), the output frame (`flat_frame`,
  `flat_note`, `card_heading`) and the flat code card (`code.rs`). Shell, fetch and read
  output end up about 82 % black over the material instead of the panel's 60 % tint.
- The queued-messages panel, the MCP notice, the read-only bar that replaces the composer,
  and the table copy chip use `surface` (and the queued-messages panel `shadow_lg`), although
  the HUD palette has a see-through overlay token (`popover`, 72 % on glass) and the panel's
  spec forbids shadows over the material.
- A permission request's summary is a `bg` box with a border that darkens again inside its
  card.

Two of the panel's keys also get in the way of quick changes:

- The panel opens its session list with Cmd/Ctrl+K, while the main window opens its session
  switcher with Cmd/Ctrl+P. The same intent has two keys.
- Cmd/Ctrl+1… show a session only while the session list is open, so switching sessions
  takes two keys (open the list, then the number) where the main window takes one.

## What Changes

- An expanded tool card is painted once: the card's frame has the fill, the blocks inside it
  (scroll wrapper, output frame, notes, the command heading, the flat code card) have none.
  In the main window this changes nothing visible (opaque over the same opaque colour).
- Over a material, the activity bar, the waiting-messages bubble and the scroll-to-latest
  pill use the composer's look: the `chip` fill with a hairline border and no glow or shadow;
  hover uses `card_hover`.
- Over a material, the queued-messages panel, the MCP notice, the read-only bar and the
  table copy chip use the `popover` fill and draw no shadow. Without a material they keep
  their current fill and shadow.
- A permission request's command summary uses a single faint fill over a material instead
  of `bg` plus a border.
- The palette's legibility tests also cover the panel's text over the `chip` fill.
- Cmd/Ctrl+P opens and closes the panel's session list, as it opens the main window's
  session switcher. Cmd/Ctrl+K is no longer bound.
- Cmd/Ctrl+1 to 8 show that session of the list from anywhere in the panel: a
  conversation, a new quick chat's bar, the session list, the model picker and the folder
  chooser. With the list closed they count its rows unfiltered, and closing the list clears
  its search, so the hint seen in the list is the key that shows that session.
- The quick panel and UI knowledge docs record the rules: one fill per card, overlays use
  `popover`, the dock uses `chip` over a material; and the panel's keys.

## Non-goals

- No change to the HUD palette's token values, the tints or the platform materials
  (`hud.rs` constants, `chrome/`).
- No change to the main window's look; it has no material, and every change there is either
  gated on the material or paints the same colour as before.
- No new token in `Palette`; the change uses `chip`, `card_hover`, `border` and `popover`.
- No re-tuning of the light panel beyond applying the same rules; its values are already a
  separate open task (`add-quick-session-panel` task 7.39).
- No work on the main window's popovers (workspace suggestions dropdown, session chrome
  menus) unless they show inside the quick panel.
- No change to the main window's keys: Cmd/Ctrl+P still opens its session switcher and
  Cmd/Ctrl+1… its sidebar sessions.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `quick-panel`: adds requirements that the conversation's floating elements and expanded
  tool details stay see-through over the material. It also modifies "Pick a session" (from
  `add-quick-session-panel`) and "Session list by keyboard", "Model picker by keyboard",
  "One sheet at a time, and the keyboard never lost" and "Shortcut hints in the platform's
  notation" (from `quick-panel-status-and-keys`). Those requirements are not yet in
  `openspec/specs/`, so this change must be archived after both of those changes; archive
  refuses a MODIFIED requirement whose spec does not exist yet.

## Impact

- Package: `querymt-gpui` only, no feature flags. Native and wasm builds both compile the
  touched files; the quick panel itself is native only, the main window renders the same
  code on the web.
- Files: `src/ui/session_view.rs` (tool card, `FadingScroll`, `flat_frame`, `flat_note`,
  `card_heading`, `halo_pill`, waiting panel, MCP notice, read-only bar), `src/ui/code.rs`
  (flat code card), `src/ui/md.rs` (table copy chip), `src/ui/inbox.rs` (permission
  summary), `src/quick/hud.rs` tests, `src/ui/keys.rs` (keymap, module doc, tests),
  `src/quick/panel.rs` (key handlers, `pick_nth`, list search, tooltips),
  `src/quick/tests.rs`, `knowledge/quick-panel.md`, `knowledge/ui.md`.
- Keymap: `cmd-k` / `ctrl-k` becomes unbound in the whole app, and the crate-internal
  `ToggleSessionList` action is removed. Users who learned ⌘K in the panel use ⌘P.
- No public Rust API, config, hook, middleware, ACP, provider, plugin contract, session DB,
  Python binding or typeshare change. Nothing is breaking.
