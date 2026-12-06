# Tasks

## Verification commands

Run these from the repository root, in the Nix devShell:

- **Check:** `cargo check -p querymt-gpui`
- **Focused tests:** `cargo t-gpui -E 'test(/<name>/)'`, which is `cargo nextest run -p querymt-gpui --bins`.
- **Format:** `cargo fmt -p querymt-gpui -- --check`
- **Clippy:** `cargo cl-gpui`, which is `clippy -p querymt-gpui --all-targets -- -D warnings`.
- **Web build:** `RUSTC_BOOTSTRAP=1 cargo build --locked -p querymt-gpui --bin querymt-gpui --target wasm32-unknown-unknown`, or `crates/querymt-gpui/web/build.sh`.

Scenario references have the form `desktop-diff-view / <Scenario name>`. Each test is named after its scenario in snake_case.

## 1. Spike and dependency (no behaviour)

- [x] 1.1 Add `diffy = "0.5"` (default features) to `crates/querymt-gpui/Cargo.toml` `[dependencies]`.
  - Verify `cargo check -p querymt-gpui` and the web build.
  - `querymt-gpui` is a hakari exclude, so confirm `cargo hakari verify` is unchanged.
- [x] 1.2 Spike `gpui_kit::component::diff` inside `SessionPane`, with a throwaway patch, on native and web. Record the outcome in design.md D1/D7:
  - the header settings: `change_indicator`, `hunk_separator`, and `render_header_suffix` for the counts;
  - whether `Diff` paints a row background and how to make it transparent inside a card;
  - that wheel scrolling passes to the transcript at the end of a card's list.
  - Done from the kit source and the app's UI tests, without a display (DEV-1); the wheel hand-over and the web run are checked in 4.4 and 5.2.

## 2. Patch building (pure, no UI)

- [x] 2.1 In a new `src/ui/diff_view.rs` (or `src/session/patch.rs` if it stays UI-free), implement the patch text for one change with `diffy::DiffOptions` (design D3):
  - file headers, and creation from `/dev/null`;
  - full context (the whole text) for every change, folded by the viewer (DEV-3);
  - hunk headers shifted by `old_start`/`new_start`, and the unanchored marker.

  Tests through `DiffFile::parse`, which assert line numbers and the unanchored marker:
  - `desktop-diff-view / Anchored edit`: `anchored_edit`
  - `desktop-diff-view / Unanchored edit`: `unanchored_edit`
- [x] 2.2 Implement per-file composition with `diffy::apply` (design D4), with a fallback to per-change sections. Tests on recorded edit sequences, including a repeated-block file:
  - `desktop-diff-view / Two edits on a known file`: `two_edits_on_a_known_file`
  - `desktop-diff-view / Edits without a known base`: `edits_without_a_known_base`
- [x] 2.3 Replace `SessionView::turn_diffs` with `SessionView::turn_patch(range)`, which keeps first-touched file order and takes counts from `ToolCall.stats` or the composed diff. Remove the per-hunk `diff_stats` calls.
  - Test: `desktop-diff-view / Turn that changed two files`: `turn_that_changed_two_files` (asserts order and counts on the patch).
  - Verify `cargo t-gpui -E 'test(/turn_that_changed_two_files|anchored_edit|unanchored_edit|two_edits_on_a_known_file|edits_without_a_known_base/)'`.

## 3. Turn changes panel on the kit diff

- [x] 3.1 Add `TurnDiffView` (key, signature, `Entity<DiffState>`) to `TurnDiff`, and rebuild its files only when the signature changes (design D2).
  - Remove `file_section`, `file_header`, `sticky_file`, the watch canvas, `expanded`, `seen_offset` and `CHANGE_LINES`.
  - Keep the frame, the separator and resize, `panel_header` and the empty note.
  - UI tests (`#[gpui_kit::test]` with the `turn_diff.rs` test harness):
    - `desktop-diff-view / Turn that changed two files`: extend `the_pill_toggles_the_turn_diff` to assert the header text `2 files +7 -1` (asserted on the `DiffView` fields the header renders, DEV-11);
    - `desktop-diff-view / Turn without displayable changes`: `turn_without_displayable_changes`;
    - `desktop-diff-view / Scrolling through a long file`: `scrolling_through_a_long_file` (the pinned header's bounds are at the panel top after `scroll_to_line`);
    - `desktop-diff-view / Scrolling does not recompute diffs`: `scrolling_does_not_recompute_diffs` (a test counter in `turn_patch` stays at 1 across scroll steps);
    - design D2, file-level scroll restore (DEV-2): `a_new_edit_keeps_the_file_at_the_top` (a running turn gains an edit while the panel is scrolled into the second file; after the rebuild the second file's header is at the panel top).
  - `hovering_show_more_asks_if_anyone_reads_this` is removed with the row cap it tested; `the_header_folds_every_file` becomes `collapse_all_files` (DEV-10).
- [x] 3.2 Wire folding to `DiffState::set_file_collapsed` / `set_all_files_collapsed` from the header click and the fold-all button. Reset folds and scroll when another turn opens.
  - `desktop-diff-view / Collapse one file`: `collapse_one_file`
  - `desktop-diff-view / Collapse all files`: `collapse_all_files`
- [x] 3.3 Install the app highlighter, `DiffFile::with_language(language_for_path)`, and the size limits (design D5). Re-set the highlighter on theme change.
  - `desktop-diff-view / Rust file is coloured`: `rust_file_is_coloured` (the keyword colour equals `highlight_code("rust", …)`'s; a sibling of `tool_output_and_fences_agree`)
  - `desktop-diff-view / Unknown language is plain`: `unknown_language_is_plain`
  - `desktop-diff-view / Theme change recolours`: `theme_change_recolours`
  - `desktop-diff-view / Colours arrive after the lines`: `colours_arrive_after_the_lines` (rows present before `run_until_parked`, styled after, scroll offset unchanged)
  - `desktop-diff-view / Turn that wrote a large file`: `turn_that_wrote_a_large_file` (20000 lines; the count of rendered rows, through the test hook `diff_view::probe`, stays at or below the viewport rows plus margin (DEV-9); the file has the language `text` (DEV-4))
  - The kit's styled runs and emphasis ranges are crate-private: colour and emphasis tests assert the highlighter function, the file's language and the inline unit (DEV-8).
- [x] 3.4 Enable word emphasis (`with_inline_unit`) and context folding (`with_context_lines(Some(3))`). Check that copy yields the code only.
  - `desktop-diff-view / One word renamed`: `one_word_renamed`
  - `desktop-diff-view / Unchanged middle of a file`: `unchanged_middle_of_a_file`
  - `desktop-diff-view / Copy two added lines`: `copy_two_added_lines` (`DiffState::selected_text` after `set_selected_lines`, and the clipboard after the copy action)
- [x] 3.5 Add `Prefs.diff_layout` (`#[serde(default)]`) and the layout toggle in `panel_header`, applied to the panel and live card states (design D6).
  - `desktop-diff-view / Switch to split`: `switch_to_split`
  - `desktop-diff-view / Layout survives a restart`: `layout_survives_a_restart` (serialize `Prefs`, reload the store, open the panel)
  - `desktop-diff-view / First start uses unified`: `first_start_uses_unified` (a `Prefs` JSON without the field)
  - The toggle's icons `Columns2` and `Rows2` are added to `web_icons!` in `src/main.rs` (DEV-12).

## 4. Edit cards on the kit diff

- [x] 4.1 Add `SessionPane.diff_cards` (call id to signature plus `Entity<DiffState>`, created on expand and dropped on collapse or when the session changes).
  - Render edit cards with `Diff` at `Density::diff_block_h`.
  - Remove `render_diff_file`, `diff_rows`, `hunk_marker` and `diff_tints`.
  - Keep the failed-output block under a failed edit.
  - Compact density forces unified.
  - Confirm with the golden session test that the rows shown are unchanged (row signatures gain only the edit card's height): `cargo t-gpui -E 'test(/golden/)'` passes without `UPDATE_GOLDEN`.
- [x] 4.2 Card tests:
  - `desktop-diff-view / Edit card is coloured`: `edit_card_is_coloured`
  - `desktop-diff-view / Multi-file edit card`: `multi_file_edit_card`
  - `desktop-diff-view / Short edit card fits its diff`: `short_edit_card_fits_its_diff`, `multi_file_edit_card_fits_its_diff`; the row count `rows_*` in `diff_view.rs`; a layout switch refits, `split_layout_refits_the_card` (DEV-13, found in the 4.4 check)
  - `desktop-diff-view / Long edit card scrolls in the diff block`: `long_edit_card_is_capped`
  - `desktop-diff-view / Wide edit card keeps its last line clear of the scrollbar`: `wide_edit_card_leaves_room_for_the_scrollbar`
- [x] 4.3 Update the existing edit-card and diff tests in `session_view.rs` that asserted `diff_rows` output, so they assert through the `DiffState` files. Verify `cargo t-gpui -E 'test(/diff/)'`.
- [x] 4.4 Visual check, which cannot be fully automated:
  - run the app with a recorded session containing a large write, a multi-edit and a Rust edit;
  - check the panel and cards in a dark and a light theme, and an edit card in the quick panel over a material, which must have no extra fill per "One fill per card";
  - check that wheel scrolling passes to the transcript at the end of an edit card's list (from 1.2, DEV-1);
  - record the result in the PR description.
  - Result (native and web): as intended, except that edit cards had empty space under short diffs and, on a wide diff, the horizontal scrollbar covered the last line. Both are fixed by DEV-13 (`short_edit_card_fits_its_diff`, `wide_edit_card_leaves_room_for_the_scrollbar`).
- [x] 4.5 Update `crates/querymt-gpui/knowledge/ui.md` ("Transcript rendering" and "One fill per card") for the kit diff, `diff_view.rs` and the card state lifetime. Verify that `repo_knowledge` stats report no stale section for `ui.md`.

## 5. Web build and integration

- [x] 5.1 Run the web build and the full `cargo t-gpui`, `cargo fmt -p querymt-gpui -- --check` and `cargo cl-gpui`.
- [x] 5.2 Manual check of `desktop-diff-view / Diff panel in the web build`, which cannot be tested automatically: serve the web build against a local `qmtcode --dashboard`, open a turn that wrote 20000 lines, and confirm the panel opens, scrolls and colours small files. Record the result in the PR description.
- [x] 5.3 Downstream: `cargo tree -i querymt-gpui --workspace --depth 1` lists no library dependents. Confirm `cargo t-agent --no-run` still builds (it uses `dashboard-server`, without the embedded web build).
- [x] 5.4 Run `openspec validate gpui-diff-viewer --strict`.
