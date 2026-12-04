# Design

## Context

See proposal.md (Why) for the elements involved. The relevant mechanics:

- The quick panel puts its own palette on the pane: `crates/querymt-gpui/src/quick/hud.rs`
  `hud_palette(user, glass)`. Over a material (`glass`) every surface token is translucent:
  `bg` black 24 %, `card` white 9 %, `chip` white 8 %, `popover` `#161616` at 72 %, and
  `surface` `#1b1e23` at 86 % ("stays nearly opaque", meant for popovers over the
  conversation). The window root lays the material tint under everything
  (`quick/chrome/mod.rs` `Chrome::surfaces`, 0.6 black on dark Liquid Glass).
- `Palette::overlay_shadow()` (`src/theme/mod.rs`) is `popover.a >= 1.`, which is true for
  every opaque palette and false only for the HUD over a material. The model picker
  (`src/ui/model_picker.rs`) already uses it to drop its shadow on glass.
- `SessionPane` knows the material (`session_pane.rs` `SessionPane::glass`, set by
  `set_glass`), and `render_session` already gates the halos and fades on it. The row
  renderers do not: `RenderCtx` (`session_view.rs`) carries only the palette.
- Translucent fills compound: n layers of black at alpha a darken by 1 − (1 − a)ⁿ. The
  attached tool card (`session_view.rs` `render_tool`, the `attached` branch) paints `p.bg`,
  then `FadingScroll` (from `scroll_area`) paints `p.bg`, then `flat_frame` / `flat_note` /
  the two rows of `card_heading` or `code.rs` `read_output`'s card paint `p.bg` again.
  These helpers are called only from inside an attached card, and `read_output` has a single
  caller, which passes `flat = true`.
- `kit::corner_mask` already does nothing for a translucent colour, so it needs no change.

The keys:

- `src/ui/keys.rs` `bind_keys` binds every app shortcut with no key context.
  `k("cmd-p", "ctrl-p")` is `ToggleSessionSwitcher`, handled by `QmtApp`'s root (the
  main window's palette in its sessions scope). `k("cmd-k", "ctrl-k")` is
  `ToggleSessionList`, handled only by the quick panel's root (`panel.rs`
  `toggle_picker`); the main window ignores it (test
  `toggle_session_list_changes_nothing_in_the_main_window`). The quick panel is its own
  window with `QuickPanel` as root, so `QmtApp`'s handlers never see its keys.
- Cmd/Ctrl+1…0 are `OpenSidebarSession { index }`. The panel handles it with `pick_nth`,
  which returns early unless `self.sheet == Sheet::Sessions`, then takes row `ix` of
  `picker_rows(cx)` (the list filtered by the search) and calls `pick`, which opens the
  session in the pane and switches to `Sheet::None` (focus on the composer).
- The list's search (`QuickPanel::query`) is never cleared: reopening the list shows the
  last search.
- Tooltips naming the list's key use `kit::tip_with_key("Sessions", &ToggleSessionList, …)`
  (`panel.rs`, header title and the bar's button); rows' hints use
  `kit::shortcut_label(&OpenSidebarSession { index }, …)`.

Only `querymt-gpui` changes, with no `cfg(feature)`. The touched `src/ui/` files build for
native and `wasm32-unknown-unknown`; `src/quick/` is native only. No wasm32-wasip1, Python or
mobile-ffi build is involved.

## Goals / Non-Goals

**Goals:**
- Each element named in the spec is at most one translucent layer over the material.
- The main window and any opaque palette render exactly as before.
- The rule is visible in the code (a named helper or a comment at the fill) so later rows do
  not reintroduce stacked fills.
- The panel opens its session list on the main window's session switcher key, and its
  number keys show a session in one key from wherever the panel's keyboard is.

**Non-Goals:**
- No new `Palette` field and no change to `hud.rs` token values.
- No restyling of the main window's popovers (`workspace_select.rs` dropdown, the session
  chrome's menus and panels), which do not show in the compact pane.
- Raised parts inside a card (the skill card's `p.card` header, diff tints, hunk markers)
  stay: they lighten or tint rather than repeat the card's darkening, which is the palette's
  intent ("wells darken it a little and raised bits lighten it").

## Decisions

### D1. Inner blocks of an attached tool card have no fill, in every palette

`FadingScroll` loses its `bg` field. `flat_frame`, `flat_note` and both rows of `card_heading`
lose `.bg(p.bg)`. `code.rs` `read_output` paints `p.bg` only when not `flat`. The attached
card's frame in `render_tool` keeps `.bg(p.bg)` and stays the one fill.

*Why unconditional:* over an opaque palette the inner fills are the same opaque colour on
top of the same colour, so removing them changes no pixel; over glass they are the bug. A
`glass` flag in `RenderCtx` would add a parameter to every row signature (and to
`RenderCtx::hash_globals`) for no visible difference.

*Alternative considered:* keep the inner fills and make the card transparent. Rejected: a
card's own rows (the header strip at `p.card.opacity(0.88)`, the truncation strip) and the
rounded border need a fill behind them, and the corner mask logic assumes the frame paints.

*Check:* `FadingScroll`'s fill was not needed to hide content: the scroll area clips its own
child, and the card frame is under it.

### D2. The dock uses the composer's look over a material

`render_session`'s `halo_pill` closure, on `glass`, returns the `chip` fill with a 1 px
`p.border` hairline instead of `p.surface`. Over glass, the waiting bubble's open state uses
`p.card_hover` (today `p.bg.blend(hover)`) and its hover `p.card_hover`; without a material
the open state keeps `p.bg.blend(hover)`, so the main window does not change (DEV-2). The scroll pill's
hover `p.card` stays. The fill choice moves into a small pure function next to the closure
(for example `dock_fill(p, glass) -> (Hsla, Option<Hsla>)`, fill and border) so a unit test
can hold it without rendering.

*Why `chip`:* it is the composer pill's fill right below the dock (D15 "pills, no cards"),
so the dock and the composer read as one floating group. The user had no preference between
`chip` and `card`; `chip` reuses a fill that is already held to the contrast contract.

*Alternative considered:* `p.popover` (72 %). Rejected: still a dark slab right above a
faint composer, which is the complaint.

### D3. Overlays use `popover` and `overlay_shadow()`

The waiting panel, `mcp_notice`, the read-only bar and `md.rs`'s table copy chip fill with
`kit::overlay_fill(p)` (new helper: `p.surface` when `p.overlay_shadow()`, else
`p.popover`), and draw their shadow only when `p.overlay_shadow()`.

*Why `overlay_shadow()` instead of `SessionPane::glass`:* `md.rs`'s `TableCard` gets only a
`Palette`, and the model picker already keys its shadow on `overlay_shadow()`, so one signal
covers every caller.

*Why keep `surface` for opaque palettes instead of always `popover`:* a theme's `popover` can
differ from its `surface`, and the main window must not change (spec scenarios "… without a
material").

### D6. Cmd/Ctrl+P is the switcher's action in both windows

The panel's root handles `ToggleSessionSwitcher` with `toggle_picker`. `ToggleSessionList`
is removed from `actions!`, with its `cmd-k` / `ctrl-k` binding, its comment, and the
main-window test `toggle_session_list_changes_nothing_in_the_main_window`. The panel's
tooltips name `&ToggleSessionSwitcher`, so they show ⌘P / Ctrl+P from the keymap. The
`keys.rs` module doc says P also opens the quick panel's session list.

*Why reuse the action:* one action means one key in both windows by construction, and a
future rebinding moves both. The two roots are in different windows, so there is no
dispatch conflict.

*Alternative considered:* bind `ToggleSessionList` to `cmd-p` too. Rejected: two
context-free bindings on one key, where GPUI resolves by binding order, and a second action
for the same intent.

*Alternative considered:* keep Cmd/Ctrl+K as an alias. Rejected by the user: the point is
one key.

This replaces the keymap note in `quick-panel-status-and-keys` (design, "New action" and the
Risks entry on a global `cmd-k`).

### D7. Number keys work everywhere in the panel

`pick_nth` loses its `Sheet::Sessions` guard. With the list open it takes row `ix` of
`picker_rows(cx)` as today. With it closed it takes row `ix` of the unfiltered list,
`picker_rows(store, "", cx)`. Leaving `Sheet::Sessions` (a pick, Esc, Cmd/Ctrl+P, or
opening another sheet) clears the list's search in `set_sheet`, the one function every
sheet change goes through, so the list always opens
unfiltered and the hint on row n is the key that shows it with the list closed. `pick`
already closes any sheet (including the model picker, without applying a model, and the
folder chooser, without applying a folder) and focuses the composer, so a number pressed
over a picker needs no extra code. A number with no such row does nothing and leaves the
open sheet as it is.

*Why clear the search:* with a kept search, the closed panel's numbers would count rows the
user cannot see, or differ from the hints they last saw.

*Alternative considered:* count the closed list with the last search. Rejected: invisible
state decides which session a key shows.

This replaces the bullet "Cmd/Ctrl+1…8 … closed they do nothing in the panel" of
`add-quick-session-panel` D16. A number in the composer reaches the panel root because the
composer's input has no `cmd-digit` binding, as with the other panel keys.

### D4. Request card summary

In `inbox.rs` `request_card`, the permission summary box keeps `p.bg` plus border when
`p.overlay_shadow()` (opaque), and over a material uses `p.chip` with no border.

### D5. Tests

- `quick/hud.rs` tests: extend `text_passes_over_the_worst_backdrop` (or add a sibling) to
  check `muted` and `text` over `chip` over the worst backdrop for every chrome, which covers
  the spec scenario "Activity text over a white window".
- Pure tests for `dock_fill` and `kit::overlay_fill`: translucent (alpha < 1) for
  `hud_palette(_, true)`, equal to the old fills for `hud_palette(_, false)` and
  `Palette::dark()` / `light()`.
- A GPUI test in `session_view.rs` tests (beside `compact_tool_call_is_one_row_until_expanded`)
  that expands a shell call in a compact pane over glass and checks the card renders
  (`tool-card-{id}` selector). The fill itself is not observable through GPUI's test context,
  so the "one layer" property is held by D1's code shape and the knowledge doc's rule.
- Keys, in `src/quick/tests.rs` with `bind_keys` and `secondary(cx, …)`: the `cmd_k_*`
  tests become `cmd_p_*` (Session list by keyboard, One sheet at a time), plus
  `cmd_k_is_free_in_the_panel`; `keys.rs`'s label test expects `{main}P` for
  `ToggleSessionSwitcher`. For D7: the closed-list assertion of
  `the_main_modifier_and_a_digit_shows_that_row_of_the_session_list` flips, and one test per
  new "Pick a session" scenario.

## Risks / Trade-offs

- [The activity bar's text sits on a much fainter fill and could lose contrast over a busy
  transcript scrolled under it] → the contrast test of D5; the transcript already scrolls
  under the composer with the same fill. A visual check over a white and a dark window is a
  task.
- [`FadingScroll`'s fill hid scroll content painting outside its bounds] → the area clips
  (`overflow_y_scroll`); verify during the visual check with a long shell output scrolled.
- [Light panel] → the same tokens are used; the light palette's `chip` is black 4 %, so a
  light dock pill is very faint. Accepted for now; the light panel's values are an open
  tuning task in `add-quick-session-panel` (7.39).
- [Users who learned ⌘K in the panel] → it now does nothing rather than something else; the
  tooltips show ⌘P.
- [A number pressed while typing switches the session] → the same as the main window's
  Cmd/Ctrl+1…; the composer's draft is treated exactly as for a pick from the list (`pick`
  is the one path).
- [Archive order] → the MODIFIED requirements exist only once `add-quick-session-panel` and
  `quick-panel-status-and-keys` are archived; `openspec validate` reports this as info only.
  Archive this change after both.
