# Deviations

## DEV-1: Spike was done from the kit source and tests, not on a display
- Ref: tasks.md 1.2; design.md D1/D7
- Planned: run `gpui_kit::component::diff` in `SessionPane` on native and web, and check wheel hand-over to the transcript.
- Implemented: read gpui-component 0.12.0 `src/diff/*`, and exercised the component through the app's own UI tests (`#[gpui_kit::test]`). Findings are in design.md "Spike outcome". The wheel hand-over at the end of a card's list and the web run could not be checked headlessly; the steps are in the 4.4 and 5.2 manual checks.
- Why: no display in this session.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: No requirement depends on running the spike on a display; the findings are in design.md "Spike outcome". tasks.md 1.2 notes it, and the wheel hand-over is added to the manual check in 4.4 (the web run is 5.2).

## DEV-2: `DiffState::set_files` resets the scroll position
- Ref: design.md D2 ("`DiffState::set_files`, which keeps the scroll position and folds")
- Planned: a changed turn keeps scroll and folds.
- Implemented: the kit's `set_files` "resets expansion, selection and viewport"; only folds of paths still present survive. A turn that gains an edit while the panel is open (running turn) therefore scrolls the panel to the top. Opening another turn resets everything, as the spec says.
- Why: kit behaviour (state.rs `set_files`); no API to keep the viewport.
- Contradicts a requirement or design decision: yes (design D2 claim; no spec scenario depends on it)
- Status: resolved
- Ruling: Contradicted design D2 ("`set_files`, which keeps the scroll position and folds"): the kit 0.12 `set_files` calls `rebuild(true)`, which resets the list, and `DiffState` exposes no scroll offset to save and restore. User decision: option (b), re-scroll to the file. `DiffView` (src/ui/diff_view.rs) now remembers the file at the top and, in `set_patch`, calls `DiffState::scroll_to_file` with it right after `set_files`, so the panel returns to that file's header (file level, not the exact line). Signal used, since the kit has no public scroll position or visible-range API: the first file header drawn by the viewer's `render_header` in each frame (`DiffView::element` starts the frame; the kit draws the pinned header, which is the file whose lines meet the viewport top, before the list rows, and rows from the top down). A file no longer in the patch is not scrolled to. Folds of files still present survive as before. Design D2 and the spike outcome are amended to the file-level restore; test `a_new_edit_keeps_the_file_at_the_top` (tasks.md 3.1) covers it and fails without the restore.

## DEV-3: Whole-file patches carry the whole text, not 3 lines of context
- Ref: design.md D3 ("Whole-file changes use n = 3"); tasks.md 2.1
- Planned: diffy context of 3 for whole-file changes.
- Implemented: every patch uses full context (`full_context`); the viewer folds with `with_context_lines(Some(3))`.
- Why: the kit retains only the source lines a patch supplies, so a fold row can show only lines that are in the patch. The spec scenario "Unchanged middle of a file" needs a click to reveal the hidden lines.
- Contradicts a requirement or design decision: no (it is what the spec requires; D3's number only)
- Status: accepted
- Ruling: D3's "n = 3" cannot meet the spec scenario "Unchanged middle of a file" (click shows the hidden lines), because the kit only has the lines a patch supplies. The decision itself (diffy patch text, viewer folds with `with_context_lines(Some(3))`) is kept; design D3 and tasks.md 2.1 are updated to full context.

## DEV-4: Size limits are per file via the language, not by clearing the highlighter
- Ref: design.md D5; tasks.md 3.3 (`turn_that_wrote_a_large_file`: "no highlighter is installed")
- Planned: files over `MAX_HIGHLIGHT_LINES` get no highlighter (`clear_syntax_highlighter`).
- Implemented: a file over the limit gets the language `text` (the app's highlighter returns no spans for it); a patch over the limit also turns word emphasis off (`with_inline_unit(None)`). `clear_syntax_highlighter` would fall back to the kit's own highlighter, which colours. The test asserts the language `text`, `DiffView.plain` and no inline unit.
- Why: kit API.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The language `text` gives the same result as no highlighter (no colours, verified by `turn_that_wrote_a_large_file`). The reviewer removed the other half of this change: turning word emphasis off for the whole viewer above the limit dropped the emphasis of every small file shown next to a large one, against "Changed words are emphasised" and beyond D5, which bounds emphasis per line only. Emphasis now stays on, bounded by `MAX_LINE_LEN`. Design D5 and tasks.md 3.3 are updated.

## DEV-5: Theme change is detected at render, not by an observer
- Ref: design.md D5 ("`SessionPane`'s existing theme observer")
- Planned: the pane's theme observer calls `set_syntax_highlighter`.
- Implemented: `SessionPane` has no theme observer; `DiffView::sync` runs on each render and re-installs the highlighter when the kit theme's `highlight_theme` `Arc` changed (`theme_change_recolours`).
- Why: no such observer exists.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Same effect as the planned observer (`theme_change_recolours` passes); D5 is updated to describe the render-time check.

## DEV-6: Header and click handling
- Ref: design.md D1 ("`render_header_suffix` for the `+a -r` counts"); spec "Files fold from their header"
- Planned: component header with a suffix for the counts; the component folds on header click.
- Implemented: `Diff::render_header` replaces the header content (icon, path, `Change i of N`, counts) because fallback sections need a label and the kit's counts would differ from `ToolCall.stats`; the kit folds only from its chevron button, so the content row has its own click that toggles `set_file_collapsed`.
- Why: kit API.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The spec only requires that clicking a file header folds it and that the header shows the path and counts; both hold (`collapse_one_file`). Design D1 is updated. The kit's chevron and the content row are siblings, so a click on the chevron does not toggle twice.

## DEV-7: Fallback sections are one viewer file per edit
- Ref: design.md D4
- Planned: one section per change with its own patch.
- Implemented: one viewer file per diff (key `path#n`, label `Change i of N` per tool call), because the kit rejects unordered hunks and unanchored snippets all number from 1. A call that edits one file twice shows two sections with the same label.
- Why: parser constraint.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: It keeps the spec's `Change i of N` per edit and respects the parser's constraints. Design D4 is updated.

## DEV-8: Tests that cannot read the kit's private presentation
- Ref: tasks.md 3.3, 3.4 (`rust_file_is_coloured`, `colours_arrive_after_the_lines`, `one_word_renamed`, `unchanged_middle_of_a_file`)
- Planned: assert styled runs and emphasis ranges.
- Implemented: the kit exposes no styled runs. Tests assert the same highlighter function gives code-block colours, the file's language, `inline_unit() == Word`, the 1/1 change counts, header positions unchanged after `run_until_parked`, and that the folded run is in the patch (`has_line`). Unanchored marker: the hunk label is crate-private, so `unanchored_edit` asserts the patch text and, through `DiffFile::parse`, the line numbers.
- Why: kit API.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Test-only; the tests assert the inputs the kit renders from (the app's highlighter, language, inline unit, patch content), which is what the app controls. tasks.md 3.3/3.4 notes it.

## DEV-9: Large-file test counts rows through a test hook
- Ref: tasks.md 3.3 `turn_that_wrote_a_large_file`
- Planned: count rendered row elements.
- Implemented: `diff_view::probe` (test only) gives the panel's `Diff` gutter markers on the first 300 lines and counts renderer calls in one frame (at most 120 allowed). The spec's "scrolls to the end" part is not exercised.
- Why: the list state is crate-private in the kit.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Test-only; the row count is measured on the real `Diff` element through a gutter-marker renderer. tasks.md 3.3 notes it.

## DEV-10: Existing "Show N more lines" test removed
- Ref: tasks.md 3.1 (remove `CHANGE_LINES`)
- Planned: not stated.
- Implemented: `hovering_show_more_asks_if_anyone_reads_this` (turn panel) removed with the row cap it tested; virtualization replaces the cap. `the_header_folds_every_file` became `collapse_all_files`.
- Why: the feature is gone.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The tested feature (the row cap and its "Show N more lines" row) is removed by design D1 (`CHANGE_LINES`). tasks.md 3.1 notes it.

## DEV-11: Panel header counts asserted from the view, not rendered text
- Ref: tasks.md 3.1 (header text `2 files +7 -1`)
- Implemented: `the_pill_toggles_the_turn_diff` asserts `DiffView.{files, added, removed}` and each file's counts from the state; the header renders them from those fields. The test session's edits were changed to give `+7 -1`.
- Why: element text is not readable in the test harness.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Test-only; the header renders exactly those fields. tasks.md 3.1 notes it.

## DEV-12: Icons added to the web build's icon list
- Ref: tasks.md 3.5
- Implemented: `Columns2` and `Rows2` (the layout toggle) added to `web_icons!` in `src/main.rs`; the test `web_icons_cover_the_app` requires it.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Needed by the web build's icon list for the new toggle; no requirement is affected. tasks.md 3.5 notes it.

## DEV-13: Edit cards fit their diff instead of a fixed height
- Ref: design.md D2 (edit cards); spec "Edit cards use the same diff view"; tasks.md 4.1, 4.4
- Planned: the card keeps a fixed `diff_block_h` height.
- Implemented: the card is as tall as its diff, up to `diff_block_h` (scaled with the code size, as the old block was). The kit's `Diff` lays its rows out in a `list` with the default sizing and `h_full`, and offers no way to size it to its rows, so `diff_view::section_rows` counts the rows the kit projects from each section's patch text (hunk and fold rows, code rows per layout, with `CONTEXT_LINES` and `MIN_COLLAPSED_LINES`, the latter now set on the state) and `DiffView::card_height` sizes them as the kit does, in whole device pixels. `RenderCtx.diff_card_h` carries the heights and is part of the row signature. Lines a reader reveals from a fold scroll inside the card. When the lines scroll sideways, the kit lays its horizontal scrollbar over the bottom of the viewer, so the card adds the scrollbar's height (`Scrollbar::width()`): whether they do is estimated as the kit does (the widest lines shaped in the code font plus the gutters, against the card's width as last laid out, which a canvas records and re-renders the pane on change).
- Why: the manual check (4.4, 5.2) found large empty space under short diffs, then the scrollbar covering the last line of a wide diff. The old block was capped (`max_h`), not fixed; design.md and the spec described it as fixed.
- Contradicts a requirement or design decision: yes, the spec's "keep its current fixed height", now "as tall as its diff, up to its current maximum height".
- Status: accepted
- Ruling: Restores the pre-change behaviour of a capped block. Spec, design D2 and knowledge/ui.md are updated; `short_edit_card_fits_its_diff`, `multi_file_edit_card_fits_its_diff`, `long_edit_card_is_capped`, `split_layout_refits_the_card`, `wide_edit_card_leaves_room_for_the_scrollbar` and the `rows_*` unit tests cover it.
