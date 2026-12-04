# Tasks

Paths are relative to `crates/querymt-gpui`. Verification commands: `cargo check -p querymt-gpui`,
`cargo t-gpui <filter>` (nextest on the bin target), `cargo fmt -p querymt-gpui -- --check`,
`cargo cl-gpui` (clippy `--all-targets -D warnings`), and
`RUSTC_BOOTSTRAP=1 cargo build --locked -p querymt-gpui --bin querymt-gpui --target wasm32-unknown-unknown` for the
web build, since `src/ui/` is shared with it.

The fills are not observable through GPUI's test context, so tests hold them at the helpers that
choose them (a `Div`'s `Styled::style().background`, or a pure function returning the colour), and
a manual check on macOS covers the rendered result.

## 1. Tool details: one fill per card

- [x] 1.1 In `src/ui/session_view.rs`, remove the inner fills of an attached tool card: drop
  `FadingScroll::bg` and its `.bg`, drop `.bg(p.bg)` from `flat_frame`, `flat_note` and both rows of
  `card_heading`, and move the attached card's frame in `render_tool` into a
  `tool_card_frame(p) -> Div` helper whose doc comment states it is the card's only fill (design
  D1). In `src/ui/code.rs` `read_output`, paint `p.bg` only when not
  `flat`. Verify: `cargo check -p querymt-gpui`; the existing `tool_output_padding_follows_the_rem_size`,
  `tool_output_lines_grow_with_the_code_size` and `compact_tool_call_is_one_row_until_expanded`
  pass.
- [x] 1.2 Add tests in `session_view.rs` tests that hold the spec scenarios at the helpers, with
  `hud_palette(&Palette::dark(), true)`:
  - `expanded_shell_output_over_glass`: `flat_frame` and `flat_note` have no background, and a
    compact pane over glass with an expanded shell call renders its `tool-card-{id}`.
  - `expanded_file_read_and_fetch_over_glass`: `code::card_fill(p, flat)`, the fill of the code
    cards `read_output` builds, is none with `flat = true` and `p.bg` with `flat = false`
    (`read_output`'s cards are returned as `AnyElement`s, which a test cannot inspect; DEV-1).
  - `expanded_edit_over_glass`: `diff_tints(p)`, used by `diff_rows`, still tints added and
    removed lines with `p.success` / `p.danger` at their alphas, and `diff_rows` still counts
    them (DEV-1).
  - `expanded_tool_details_without_a_material`: with `Palette::dark()`, `tool_card_frame` still
    has `p.bg`, so its look is unchanged.

  Covers `quick-panel` / Expanded shell output over glass, Expanded file read and fetch over
  glass, Expanded edit over glass, and Expanded tool details without a material. Verify:
  `cargo t-gpui -E 'test(/expanded_/)'`.

## 2. Activity row floats like the composer

- [x] 2.1 Add a pure `dock_fill(p: &Palette, glass: bool) -> (Hsla, Option<Hsla>)` (fill, border)
  in `session_view.rs` and use it in `render_session`'s `halo_pill`. Over glass it returns
  `p.chip` with a `p.border` hairline and no shadow; without glass it returns `p.bg` with the
  existing halo shadows. Over glass, change the waiting bubble's open fill from
  `p.bg.blend(hover)` to `p.card_hover`; without a material it stays as it was (design D2,
  DEV-2). Verify: `cargo check -p querymt-gpui`; `the_dock_row_grows_with_the_rem_size`
  passes.
- [x] 2.2 Add tests `running_tool_over_glass` and `waiting_messages_and_scroll_button_over_glass`
  (`dock_fill(hud_palette(dark, true), true)` is translucent, with alpha below 0.2, and equals the
  composer's `chip`), and `activity_row_without_a_material` (`dock_fill(p, false)` is `p.bg` for
  `Palette::dark()`, `Palette::light()` and the opaque HUD palette). Covers `quick-panel` /
  Running tool over glass, Waiting messages and scroll button over glass, and Activity row without
  a material. Verify: `cargo t-gpui -E 'test(/over_glass|without_a_material/)'`.
- [x] 2.3 In `src/quick/hud.rs` tests, add `activity_text_over_a_white_window`: for every chrome
  in `every_chrome()`, `text` and `muted` over `chip` over the material's worst backdrop keep
  at least 4.5:1, computed the same way as `text_passes_over_the_worst_backdrop` (design D5).
  The test reads `p.chip`, what `dock_fill` returns over glass, since `dock_fill` is private to
  `session_view` (DEV-3).
  Covers `quick-panel` / Activity text over a white window. Verify:
  `cargo t-gpui -E 'test(/activity_text_over_a_white_window/)'`. If a chrome fails, report it
  and stop rather than changing token values, which is out of scope (proposal Non-goals).

## 3. Floating panels are see-through

- [x] 3.1 Add `kit::overlay_fill(p: &Palette) -> Hsla` in `src/ui/kit.rs` (`p.surface` when
  `p.overlay_shadow()`, else `p.popover`). Use it for the waiting panel, `mcp_notice` and the
  read-only bar in `session_view.rs` and for the table copy chip in `src/ui/md.rs`, and draw the
  waiting panel's `shadow_lg` only when `p.overlay_shadow()` (design D3). Verify:
  `cargo check -p querymt-gpui`; the find-bar and table tests in `md.rs` pass.
- [x] 3.2 Add tests in `kit.rs`: `waiting_messages_list_over_glass`, `read_only_session_over_glass`
  and `mcp_notice_and_table_copy_button_over_glass` (`overlay_fill(hud_palette(dark|light, true))`
  equals `popover` with alpha below 1, and `overlay_shadow()` is false), and
  `floating_panels_without_a_material` (`overlay_fill` equals `surface` and `overlay_shadow()` is
  true for `Palette::dark()`, `Palette::light()` and `hud_palette(_, false)`). Covers
  `quick-panel` / Waiting-messages list over glass, Read-only session over glass, MCP notice and
  table copy button over glass, and Floating panels without a material. Verify:
  `cargo t-gpui -E 'test(/over_glass|without_a_material/)'`.

## 4. Request card summary

- [x] 4.1 In `src/ui/inbox.rs` `request_card`, draw the permission summary with `p.chip` and no
  border when `!p.overlay_shadow()`, and keep `p.bg` with its border otherwise (design D4). Pull
  the choice into a pure `summary_fill(p) -> (Hsla, Option<Hsla>)`, and add the test
  `permission_request_over_glass` (translucent `chip`, no border over glass; `p.bg` and `p.border`
  for `Palette::dark()`). Covers `quick-panel` / Permission request over glass. Verify:
  `cargo t-gpui -E 'test(/permission_request_over_glass/)'`.

## 5. Keys

- [x] 5.1 Cmd/Ctrl+P opens the session list (design D6). In `src/ui/keys.rs`, remove
  `ToggleSessionList` from `actions!`, its `k("cmd-k", "ctrl-k")` binding and comment, and the
  test `toggle_session_list_changes_nothing_in_the_main_window`; update the module doc ("O and K
  belong to the quick panel" becomes: O belongs to the quick panel, which also answers P with its
  session list). In `src/quick/panel.rs`, handle `ToggleSessionSwitcher` on the root with
  `toggle_picker`, name `&ToggleSessionSwitcher` in both `tip_with_key("Sessions", …)` tooltips,
  and update the "Cmd/Ctrl+K" comments. Verify: `cargo check -p querymt-gpui`;
  `rg -n 'ToggleSessionList|cmd-k|ctrl-k' crates/querymt-gpui/src` is empty.
- [x] 5.2 Key tests in `src/quick/tests.rs`: rename `cmd_k_opens_and_closes_the_session_list`,
  `cmd_k_opens_the_session_list_from_a_new_quick_chats_bar` and
  `cmd_k_puts_the_keyboard_on_the_search` to `cmd_p_*` pressing `secondary(cx, "p")`, switch the
  Cmd+M / Cmd+K alternation tests (comments at the "Session list by keyboard" and "One sheet at a
  time" tests) to P, and add `cmd_k_is_free_in_the_panel` (list open and closed: the sheet is
  unchanged after Cmd/Ctrl+K). In `keys.rs`, the label test reads
  `shortcut_label(&ToggleSessionSwitcher)` and expects `{main}P`. Covers `quick-panel` / Open the
  session list, Close it again, Cmd/Ctrl+K is free, Cmd+M twice, Model picker then session list,
  Session list then model picker, Alternating keys, Tooltip on macOS. Verify:
  `cargo t-gpui -E 'test(/cmd_p_|cmd_k_is_free|shortcut_label|alternat|sheet/)'`.
- [x] 5.3 Number keys everywhere (design D7). In `panel.rs`, drop `pick_nth`'s
  `Sheet::Sessions` guard; with the list closed take row `ix` of `picker_rows(store, "", cx)`.
  In `set_sheet`, which every sheet change goes through (also the model picker and the folder
  chooser replacing the list), clear `query` when leaving `Sheet::Sessions`. Update `pick_nth`'s doc and
  the `OpenSidebarSession` handler comment. Verify: `cargo check -p querymt-gpui`;
  `the_session_list_takes_the_arrows_and_enter` passes.
- [x] 5.4 Tests in `src/quick/tests.rs`: in
  `the_main_modifier_and_a_digit_shows_that_row_of_the_session_list`, the closed-list press now
  shows `b`; add `switch_by_number_from_a_conversation` (panel on A, Cmd/Ctrl+2 shows B, no sheet,
  composer focused), `switch_by_number_from_a_new_quick_chat`,
  `switch_by_number_over_a_picker` (model picker and folder chooser: the sheet closes, the picks
  are unchanged, the session shown), `the_list_opens_unfiltered` (type, Esc, reopen: the search is
  empty; and `the_list_opens_unfiltered_after_the_model_picker_replaced_it`: type, Cmd/Ctrl+M,
  Esc, reopen) and `no_session_at_that_number` (two sessions, Cmd/Ctrl+5 with the list open and closed
  changes nothing). Covers `quick-panel` / Pick a session: React to a running session (existing
  pick tests), Switch by number from a conversation, Switch by number from a new quick chat,
  Switch by number over a picker, The list opens unfiltered, No session at that number. Verify:
  `cargo t-gpui -E 'test(/switch_by_number|opens_unfiltered|no_session_at_that_number|a_digit/)'`.

## 6. Docs

- [x] 6.1 Update `knowledge/quick-panel.md` ("Look and motion"): over a material, the dock uses
  `chip` like the composer, overlays in the pane use `kit::overlay_fill` with no shadow, and a
  tool card paints one fill. Update `knowledge/ui.md` ("Transcript rendering" or "Theme and
  palette") with the one-fill-per-card rule and `kit::overlay_fill`. Verify: both files mention
  `overlay_fill` and the one-fill rule, and their `knowledge_sources` paths still exist.
- [x] 6.2 Record the panel's keys: in `knowledge/quick-panel.md`, Cmd/Ctrl+P toggles the session
  list (the main window's `ToggleSessionSwitcher`), Cmd/Ctrl+1…8 show that session from anywhere
  in the panel (unfiltered when the list is closed, whose search clears on close); in
  `knowledge/ui.md` "Keys", `ToggleSessionSwitcher` and `OpenSidebarSession` are also handled by
  the quick panel's root. Verify: neither file mentions Cmd/Ctrl+K or `ToggleSessionList`.

## 7. Integration checks

- [x] 7.1 Run `cargo check -p querymt-gpui`, `cargo t-gpui`, `cargo fmt -p querymt-gpui -- --check`,
  `cargo cl-gpui` and the wasm32 build. Verify: all pass; record the nextest counts here.
  Result: `cargo t-gpui` 1303 passed, 9 skipped (review); fmt, `cargo cl-gpui` and the wasm32 build (`-p querymt-gpui`) pass.
  `querymt-gpui` has no downstream packages in the workspace.
- [x] 7.2 Manual check on macOS, dark app theme, Liquid Glass (or the visual-effect material),
  over a white window and over a dark window. Check:
  - an expanded shell call, a read, a fetch and an edit are each one translucent layer;
  - the activity bar and the waiting bubble look like the composer and their text is readable;
  - over a white window, the activity bar's preview text (" · command", in the palette's `dim`
    colour, computed at only ~1.9–2.9:1 over glass) is legible; note the result, no token change
    is planned for it in this change;
  - the waiting list, a read-only session's bar and a table's copy button are translucent with
    no shadow;
  - a long shell output scrolls without painting outside its card (design Risks);
  - ⌘P opens and closes the session list, ⌘K does nothing, and the header title's and the bar's
    tooltips show ⌘P;
  - ⌘2 shows the list's second session from a conversation, from a new quick chat's bar, from the
    model picker and from the folder chooser; after a search, Esc and ⌘P the list opens empty;
  - in the main window, ⌘P and ⌘1… behave as before.

  Repeat once with the light app theme and once in the main window to confirm the main window is
  unchanged. Verify: each item noted here pass or fail, with a screenshot.
- [x] 7.3 Run `openspec validate quick-panel-glass-surfaces --type change --strict --no-interactive`.
  Verify: the change is valid.

## Workflow follow-up

- Archive after `add-quick-session-panel` and `quick-panel-status-and-keys`, so these
  `quick-panel` requirements are added to the main spec those changes create, and the MODIFIED
  requirements (Pick a session; Session list by keyboard; Model picker by keyboard; One sheet at a
  time, and the keyboard never lost; Shortcut hints in the platform's notation) find their
  targets. Archive refuses them before that.
