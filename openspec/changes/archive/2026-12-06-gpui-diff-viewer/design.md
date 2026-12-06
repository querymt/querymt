# Design: Diff viewer in QueryMT Desktop

## Context

See proposal.md, "Why". The relevant current code is below. File paths are relative to `crates/querymt-gpui`.

### Where the diffs come from

- **`src/session.rs` `Diff`** has fields `path`, `old: Option<String>`, `new`, `old_start`, `new_start` and `snippet`. It holds either:
  - whole-file text from an agent-sent ACP diff (`snippet == false`), or
  - a snippet built from edit arguments by `synthesized_diffs`. Here line anchors come from the edit receipt (`parse_receipt`) only when its hunk sizes match.
- **`diff_stats`** runs `similar::TextDiff` once, when the diffs arrive. The result is stored in `ToolCall.stats`.

### How the turn changes panel works today

- `src/session/view.rs` `SessionView::turn_diffs` builds `Vec<TurnDiffFile>`, one `TurnDiffChange` per tool call per file. It runs `diff_stats` again for each hunk and clones every `Diff`.
- `src/ui/turn_diff.rs` `SessionPane::with_turn_diff` calls `turn_diffs` on **every render**.
- `turn_diff_panel` then builds `file_section` for every file. Each section calls `src/ui/session_view.rs` `diff_rows`, which runs `similar` again, copies the old text, and builds about four elements per line, up to `CHANGE_LINES` (400) per change, for every file, inside one non-virtualized `overflow_y_scroll` div.
- A `canvas` "watch" calls `cx.notify()` on every change of the scroll offset, to move the hand-made sticky header (`sticky_file`). So every scroll frame rebuilds the whole panel. That is the CPU/GPU cost the user sees.

### Edit cards

`render_diff_file` in `session_view.rs` draws edit cards with the same `diff_rows` inside a `scroll_area` capped at `Density::diff_block_h` (`max_h`: a short diff is as tall as its lines). There are no syntax colours anywhere in diffs.

### What the app already has

- **Syntax colouring:** `src/highlight.rs` `highlight_code(language, code, resolver)` (syntect + two-face, a cached `SyntaxSet`) and `src/ui/code.rs` `language_for_path`. Markdown fences and read output use them.
- **The kit diff component:** gpui-kit 0.12.0, pinned with its `syntect` feature on, ships `gpui_kit::component::diff`:
  - `DiffFile::parse` takes a unified or Git patch and returns one `DiffFile` per file.
  - `DiffState` is a retained entity holding the files. It also offers `with_mode` (`Unified`/`Split`), `with_context_lines`, `with_syntax_highlighter`, `with_syntax_max_line_length`, `with_inline_unit`, `with_inline_max_line_length`, `set_files`, `set_mode`, `set_file_collapsed` / `set_all_files_collapsed` and `scroll_to_file`.
  - `Diff` is a `RenderOnce` element with `sticky_header`, `line_number`, `soft_wrap`, `change_indicator`, `hunk_separator`, `header_visible` and `render_header_*` slots.
  - Rows go into a virtual `list`. Syntax and word emphasis are prepared per hunk side with `background_spawn`.
- **Preferences:** `src/store.rs` `Prefs` already persists `turn_diff_width`.
- **Card fill rule:** `knowledge/ui.md`, "One fill per card": a block inside an attached tool card paints no fill of its own, because over the quick panel's translucent material each extra fill darkens it.

## Goals / Non-Goals

**Goals:**

- The cost of showing and scrolling a diff is bounded by what is visible, not by the turn's size.
- One diff renderer for the panel and for edit cards, so they look the same, colour the same and can be tested together.
- No diff work in `render`. Patches are built when tool calls change and cached by content.

**Non-Goals:** see the proposal. Within the design:
- No change to the projection rows of the virtualized transcript. Row signatures keep their inputs and gain one: the height of an expanded edit card (see "Edit cards"), so a card that changes height is measured again.
- No change to how `synthesized_diffs` anchors snippets.

## Decisions

### D1. Use the kit's `Diff` and remove the hand-built rows

- The panel and edit cards render `gpui_kit::component::diff::Diff` over a retained `Entity<DiffState>`.
- Removed:
  - `diff_rows`, `hunk_marker` and `diff_tints` in `session_view.rs`;
  - `file_section`, `file_header`, `sticky_file`, the watch canvas, `TurnDiff.expanded`, `TurnDiff.seen_offset` and `CHANGE_LINES` in `turn_diff.rs`.
- Kept: the panel frame, the separator and resize (`turn_diff_separator`, `finish_turn_diff_resize`), `panel_header`, and the empty note.
- File headers keep the component's header shell and collapse chevron; `render_header` draws their content (icon, workspace-relative path, `Change i of N` label of a fallback section, and the `+a -r` counts from the patch, which equal `ToolCall.stats` because both come from `patch::diff_counts`). The whole content row also folds the file on click, since the kit folds only from its chevron (DEV-6). Folding uses `DiffState::set_file_collapsed` / `set_all_files_collapsed` instead of `TurnDiff.collapsed`.

**Alternatives considered:**

- **Virtualize the current rows ourselves** (a `list` over our own rows). That fixes the CPU cost but still needs pinned headers, colouring, word diff, folding, split layout and selection written by hand. The kit already has all of these, tested, in the version we pin.
- **Embed a code editor (`Editor`) in diff mode.** It is heavier, editable by design, and has no split view.

### D2. Patches are built once, off render, and cached by content

```mermaid
flowchart LR
    A[ToolCall diffs change] --> B[TurnPatch::build: compose per file D4, diffy patch text D3]
    B --> C[DiffFile::parse]
    C --> D{signature changed?}
    D -- yes --> E[DiffState::set_files, then scroll_to_file of the file that was at the top]
    D -- no --> F[keep state, scroll, folds]
    E --> G[Diff::new state renders visible rows]
    F --> G
```

- **Panel state.** A new `src/ui/diff_view.rs` owns `DiffView { signature, state: Entity<DiffState>, .. }` (headers, counts, theme). The panel holds `TurnDiffView { key, diff: DiffView }` in `TurnDiff` (`src/ui/turn_diff.rs`).
  - `key` is `(session key, turn id)`.
  - `signature` is the list of `ToolCall::uid` of the turn's edit calls: a counter value given to each call the projection builds, unique for the life of the process. A changed call is built again with a new `uid`, so the signature changes exactly when a call changes. An `Arc` address is not used: it can be reused once the old call is freed, and a signature that kept only the address could match a later, different call. The transcript's row signatures hash the same `uid`.
  - On render, `with_turn_diff` compares signatures. Only on a change does it rebuild the files and call `DiffState::set_files`. That keeps the folds of files still present but resets the viewport (kit 0.12), so the scroll position is restored at file level (DEV-2): `DiffView` remembers the file at the top of the viewer and calls `DiffState::scroll_to_file` with it after `set_files`. A running turn that gains an edit therefore stays at the same file, shown from its header; the exact line is not kept.
  - The file at the top is read from the drawing, because the kit exposes no scroll position: each `DiffView::element` starts a frame, and the first file header the viewer's `render_header` draws in that frame is the file at the top (the pinned header is drawn before the rows, and rows from the top down). A file that is gone from the new patch is not scrolled to, so the panel starts at the top.
  - It no longer calls `turn_diffs` per frame.
- **Where the patch is built.** `SessionView::turn_diffs` is replaced by `SessionView::turn_patch(range) -> TurnPatch`, which holds per-file patch text plus `(added, removed)` counts. The counts are those of the patch of each section (the composed diff, or the one change), which equal `ToolCall.stats` for a call's own change because both use `patch::diff_counts`. There is no separate `diff_stats` per hunk any more.
  - The build is synchronous on the update that opens the panel or changes the turn. It is one diff per file change, done once.
  - The expensive parts (syntax and word emphasis) are the component's job, on the background executor.
- **Edit cards.** `SessionPane` holds `diff_cards: HashMap<String, DiffView>` (each with its signature and `Entity<DiffState>`), keyed by tool call id, kept by `SessionPane::sync_diff_cards` on each render.
  - An entry is created when a card is first expanded, and removed when the card collapses, the call leaves the view or the session changes.
  - The map is bounded by expanded cards. Collapsing a card drops its state, the same lifetime as `SessionPane.expanded`.
  - The row's element is built from the entity. The card is as tall as its diff, up to `diff_block_h` (DEV-13): the kit's list cannot size itself to its rows, so `DiffView::card_height` counts them from the patch, and the height is part of the row signature, so the transcript measures a card again when its layout or folds change its height.

### D3. Patch text is generated with `diffy`

- For each change, `diffy::DiffOptions::new().set_context_len(n).set_original_filename("a/<path>").set_modified_filename("b/<path>").create_patch(old, new)` yields a `Patch` whose `Display` is unified diff text.
  - That text is fed to `DiffFile::parse`, so the component gets real file paths, hunks and counts.
  - A new file (`old == None`) is written as a creation: `--- /dev/null`.
- **Anchors.** diffy numbers hunks relative to the snippet.
  - For an anchored snippet, the `@@ -a,b +c,d @@` lines of the generated text are shifted by `old_start - 1` / `new_start - 1`. This is a small function, tested by round trip through `DiffFile::parse`.
  - An unanchored snippet keeps numbers from 1, and its hunk header gets the unanchored marker the spec requires (`@@ … @@` today).
- **Context.** Every patch carries its whole text (`n` covers both sides), and the component folds unchanged runs beyond 3 lines around a change (`with_context_lines(Some(3))`). The kit keeps only the source lines a patch supplies, so a fold row can reveal only lines that are in the patch; this is what the "Unchanged middle of a file" scenario needs (DEV-3). Snippets are shown in full, as today: the kit folds for the whole viewer, not per file, so a viewer whose sections are all snippets sets no context limit (nothing folds), and one with any whole-file section folds (a click on a fold row shows the lines).
- **Line endings.** Line ending and "no newline at end of file" markers follow diffy's output, which `DiffFile::parse` understands.

**Alternatives considered:**

- **`similar`'s `unified_diff()`.** It is already a dependency and also writes headers and context. It is not chosen because D4 needs diffy's `apply` anyway, and one crate for both creating and applying patches keeps them consistent. `diff_stats` (the `+a -r` counts of `ToolCall.stats`) also uses diffy, on the same texts as the patch (`patch::diff_counts`), so the tool row, the edit card and the panel always show the same numbers; `similar` is no longer a dependency of the app.
- **Building hunks by hand from `similar` ops.** That is what `diff_rows` does today, and it is what this change removes.
- **`imara-diff`.** It is faster on huge inputs, but the component computes word diffs itself and patch creation is not the bottleneck.

### D4. Composing successive edits of one file with `diffy::apply`

For each file, in turn order:

1. **Base.** The base is known when the file's first change in the turn is whole-file (`snippet == false`): base = `old`, or empty for a creation, and current = its `new`.
2. **Applying later changes:**
   - **Whole-file change:** its `old` must equal current; then current = its `new`.
   - **Snippet change:** build its patch (D3, anchored when known) and `diffy::apply(current, &patch)`. diffy relocates hunks whose line numbers are off, as `patch` does, and fails when the context does not match. An edit with no known position composes only when its old text occurs exactly once in current: `diffy::apply` replaces one place, so an edit that hits several (`replace_all`, repeated text) falls back to separate sections.
3. **Result.** If every step succeeds, the file shows one diff, base to current. If any step fails, or there is no base, the file falls back to one section per change (`Change i of N`), each with its own patch, as today. Each fallback section is its own viewer file, because the kit's parser rejects out-of-order hunks and unanchored snippets all number from 1. Its key (the file name in the patch headers) is `f<file>.<n>`, or `f<file>` for a file with one section: the keys are made from indexes, so they are unique across the turn and no file name can collide with one; the header shows the file's path from `PatchFile::path`. The label counts edits, in order, so a `multiedit` of one file shows `Change 1 of N` to `Change N of N` (DEV-7). Files are grouped by their path relative to the workspace, so an absolute path from the agent and a relative one from an edit's arguments are one file.

This is the spec's "Successive edits of one file show as one diff when composable". The rule is deterministic and is tested on recorded edit sequences.

### D5. Colours come from the app's highlighter

- `DiffState::with_syntax_highlighter(|lang, text| highlight::highlight_code(lang, text, theme))`. `DiffFile::with_language(language_for_path(path))` sets the language.
- So diffs, code blocks and read output share one grammar cache and one colour mapping. The existing test `tool_output_and_fences_agree` gets a diff sibling.
- On theme change, `DiffView::sync`, which runs on each render of the panel and cards, sees that the kit theme's `highlight_theme` changed and calls `set_syntax_highlighter` with the new theme on that `DiffState`. `SessionPane` has no theme observer to hook into (DEV-5).
- **Limits:**
  - `with_syntax_max_line_length(1000)` and `with_inline_max_line_length(1000)`; word emphasis is otherwise on for every file, because the kit has no per-file switch;
  - files over `MAX_HIGHLIGHT_LINES = 5000` changed lines get the language `text`, for which the app's highlighter returns no spans, so a 20000-line write is shown plainly at once. `clear_syntax_highlighter` is not used: it falls back to the kit's own highlighter, which colours (DEV-4).

  These constants live in `diff_view.rs` and are covered by the large-file scenario.

**Alternative considered:** the kit's built-in highlighter. Its colour mapping could differ from Markdown fences and read output in the same theme.

### D6. Layout preference

- `Prefs.diff_layout: Option<DiffLayout>` (`unified` | `split`, `#[serde(default)]`). An absent value means unified.
- A toggle button sits in `panel_header` next to fold-all. Changing it saves the preference through `update_prefs`, like `turn_diff_width`, and re-renders; `DiffView::sync`, run on each render of the panel and every live card, then calls `DiffState::set_mode` where the mode differs.
- **Compact density** (quick panel): cards always use unified, because a split view at that width is unreadable. The panel is not shown there.

### D7. Fill and theme

- **Fill.** The component paints from `cx.theme()`. `crate::theme::apply` already installs the app palette into the kit theme, so colours match.
- **One fill per card.** The task 1 spike checks whether `Diff` paints a background over its rows.
  - If it does, the card and panel give the element a transparent background through its `Styled` refinement.
  - If the component offers no way to drop it, the spike records the gap and the quick-panel card uses the component as is, with the material check done visually (task 4.4).

### D8. Web build

- `background_spawn` runs on the single browser thread. Preparation is per hunk side, so it interleaves with frames but competes with them.
- The size limits in D5 bound the worst case. Task 5.2 checks a 20000-line turn in the web build.

## Spike outcome (task 1.2)

Read from gpui-component 0.12.0 `src/diff` and exercised through the app's tests; see deviations DEV-1.

- **Header settings:** `change_indicator(Bars)` and `hunk_separator(Metadata)`. `Metadata` is the only separator that shows the hunk header, which carries the `unanchored` marker (D3). `render_header` (not `render_header_suffix`) draws the path, the `Change i of N` label and the counts; the kit's collapse chevron and shell stay (DEV-6).
- **Background (D7):** `Diff` paints `theme.background` on its root and then applies the caller's `Styled` refinement, so `.bg(transparent_black())` and `.border_0()` remove the fill and frame. The pinned header bar takes `props.style.background`, so a transparent viewer would show rows through its pinned header: edit cards use `sticky_header(false)`, the panel keeps the opaque default. The card's quick-panel material check stays in task 4.4.
- **Wheel hand-over:** not checked in the spike (no display); the list is wrapped in the kit's `ScrollBounce`. Task 4.4's manual check covers it.
- **State API:** `set_files` resets the viewport and the scroll offset is crate-private; the panel restores the file at the top with `scroll_to_file` (D2, DEV-2). `selected_text` and `set_selected_lines` work as the design assumes. `clear_syntax_highlighter` returns to the kit's colours, so size limits use the language `text` (DEV-4). The list state is crate-private (DEV-9).

## Risks / Trade-offs

- **[The component's look differs from the current cards: header layout, signs, hunk separators]** → Use `change_indicator(Bars)` or `Signs` and `hunk_separator(Simple)` to stay close to today's look. The spike picks the settings, and screenshots are reviewed (task 4.4).
- **[Nested scrolling inside the virtualized transcript]** → Cards already nest a height-capped `scroll_area`. The component owns its scrolling the same way. The spike did not check that wheel events still reach the transcript once the card's list is at its end (no display); the manual check in task 4.4 did, and recorded the result.
- **[diffy relocates a hunk to the wrong place in a file with repeated context]** → Composition only replaces per-change sections when every step applies. A wrong relocation can only happen when context lines match elsewhere. The recorded-sequence tests include a repeated-block case, and the risk is accepted.
- **[Kit API drift on a gpui-kit bump]** → The diff module is used through `diff_view.rs` only.

## Migration Plan

- There is no data migration. `Prefs` gains an optional field. Older preference files load with `#[serde(default)]`.
- **Rollback** is reverting the change. Older builds ignore the `diff_layout` field, because `Prefs` (`src/store.rs`) does not deny unknown fields.
