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

`render_diff_file` in `session_view.rs` draws edit cards with the same `diff_rows` inside a fixed-height `scroll_area` (`Density::diff_block_h`). There are no syntax colours anywhere in diffs.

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
- No change to the projection rows or row signatures of the virtualized transcript.
- No change to how `synthesized_diffs` anchors snippets.

## Decisions

### D1. Use the kit's `Diff` and remove the hand-built rows

- The panel and edit cards render `gpui_kit::component::diff::Diff` over a retained `Entity<DiffState>`.
- Removed:
  - `diff_rows`, `hunk_marker` and `diff_tints` in `session_view.rs`;
  - `file_section`, `file_header`, `sticky_file`, the watch canvas, `TurnDiff.expanded`, `TurnDiff.seen_offset` and `CHANGE_LINES` in `turn_diff.rs`.
- Kept: the panel frame, the separator and resize (`turn_diff_separator`, `finish_turn_diff_resize`), `panel_header`, and the empty note.
- File headers use the component's own header with `render_header_suffix` for the `+a -r` counts. Folding uses `DiffState::set_file_collapsed` / `set_all_files_collapsed` instead of `TurnDiff.collapsed`.

**Alternatives considered:**

- **Virtualize the current rows ourselves** (a `list` over our own rows). That fixes the CPU cost but still needs pinned headers, colouring, word diff, folding, split layout and selection written by hand. The kit already has all of these, tested, in the version we pin.
- **Embed a code editor (`Editor`) in diff mode.** It is heavier, editable by design, and has no split view.

### D2. Patches are built once, off render, and cached by content

```mermaid
flowchart LR
    A[ToolCall diffs change] --> B[TurnPatch::build: compose per file D4, diffy patch text D3]
    B --> C[DiffFile::parse]
    C --> D{signature changed?}
    D -- yes --> E[DiffState::set_files]
    D -- no --> F[keep state, scroll, folds]
    E --> G[Diff::new state renders visible rows]
    F --> G
```

- **Panel state.** A new `src/ui/diff_view.rs` owns `TurnDiffView { key, signature, state: Entity<DiffState> }`, held in `TurnDiff`.
  - `key` is `(session key, turn id)`.
  - `signature` is the list of `(tool call id, Arc<ToolCall> pointer)` of the turn's edit calls. It uses the same `Arc` identity the transcript's row signatures use, so it changes exactly when a call changes.
  - On render, `with_turn_diff` compares signatures. Only on a change does it rebuild the files and call `DiffState::set_files`, which keeps the scroll position and folds.
  - It no longer calls `turn_diffs` per frame.
- **Where the patch is built.** `SessionView::turn_diffs` is replaced by `SessionView::turn_patch(range) -> TurnPatch`, which holds per-file patch text plus `(added, removed)` counts. The counts are taken from `ToolCall.stats` where one call edits one file, and from the composed diff otherwise. There is no `diff_stats` per hunk any more.
  - The build is synchronous on the update that opens the panel or changes the turn. It is one diff per file change, done once.
  - The expensive parts (syntax and word emphasis) are the component's job, on the background executor.
- **Edit cards.** `SessionPane` holds `diff_cards: HashMap<String, (signature, Entity<DiffState>)>`, keyed by tool call id.
  - An entry is created when a card is first expanded, and removed when the call leaves the view or the session changes.
  - The map is bounded by expanded cards. Collapsing a card drops its state, the same lifetime as `SessionPane.expanded`.
  - The row's element is built from the entity, so the transcript's row signatures and measured heights are unchanged. The card keeps its fixed `diff_block_h` height, so measurement is stable.

### D3. Patch text is generated with `diffy`

- For each change, `diffy::DiffOptions::new().set_context_len(n).set_original_filename("a/<path>").set_modified_filename("b/<path>").create_patch(old, new)` yields a `Patch` whose `Display` is unified diff text.
  - That text is fed to `DiffFile::parse`, so the component gets real file paths, hunks and counts.
  - A new file (`old == None`) is written as a creation: `--- /dev/null`.
- **Anchors.** diffy numbers hunks relative to the snippet.
  - For an anchored snippet, the `@@ -a,b +c,d @@` lines of the generated text are shifted by `old_start - 1` / `new_start - 1`. This is a small function, tested by round trip through `DiffFile::parse`.
  - An unanchored snippet keeps numbers from 1, and its hunk header gets the unanchored marker the spec requires (`@@ … @@` today).
- **Context.** Whole-file changes use `n = 3`, and the component folds longer unchanged runs (`with_context_lines(Some(3))`). Snippets are shown in full: `n` is the snippet's length, so no line of an edit's arguments is folded away, as today.
- **Line endings.** Line ending and "no newline at end of file" markers follow diffy's output, which `DiffFile::parse` understands.

**Alternatives considered:**

- **`similar`'s `unified_diff()`.** It is already a dependency and also writes headers and context. It is not chosen because D4 needs diffy's `apply` anyway, and one crate for both creating and applying patches keeps them consistent. `similar` stays only for `diff_stats`.
- **Building hunks by hand from `similar` ops.** That is what `diff_rows` does today, and it is what this change removes.
- **`imara-diff`.** It is faster on huge inputs, but the component computes word diffs itself and patch creation is not the bottleneck.

### D4. Composing successive edits of one file with `diffy::apply`

For each file, in turn order:

1. **Base.** The base is known when the file's first change in the turn is whole-file (`snippet == false`): base = `old`, or empty for a creation, and current = its `new`.
2. **Applying later changes:**
   - **Whole-file change:** its `old` must equal current; then current = its `new`.
   - **Snippet change:** build its patch (D3, anchored when known) and `diffy::apply(current, &patch)`. diffy relocates hunks whose line numbers are off, as `patch` does, and fails when the context does not match.
3. **Result.** If every step succeeds, the file shows one diff, base to current. If any step fails, or there is no base, the file falls back to one section per change (`Change i of N`), each with its own patch, as today.

This is the spec's "Successive edits of one file show as one diff when composable". The rule is deterministic and is tested on recorded edit sequences.

### D5. Colours come from the app's highlighter

- `DiffState::with_syntax_highlighter(|lang, text| highlight::highlight_code(lang, text, theme))`. `DiffFile::with_language(language_for_path(path))` sets the language.
- So diffs, code blocks and read output share one grammar cache and one colour mapping. The existing test `tool_output_and_fences_agree` gets a diff sibling.
- On theme change, `SessionPane`'s existing theme observer calls `set_syntax_highlighter` with the new theme on live `DiffState`s.
- **Limits:**
  - `with_syntax_max_line_length(1000)` and `with_inline_max_line_length(1000)`;
  - files over `MAX_HIGHLIGHT_LINES = 5000` changed lines get no highlighter (`clear_syntax_highlighter`), so a 20000-line write is shown plainly at once.

  These constants live in `diff_view.rs` and are covered by the large-file scenario.

**Alternative considered:** the kit's built-in highlighter. Its colour mapping could differ from Markdown fences and read output in the same theme.

### D6. Layout preference

- `Prefs.diff_layout: Option<DiffLayout>` (`unified` | `split`, `#[serde(default)]`). An absent value means unified.
- A toggle button sits in `panel_header` next to fold-all. Changing it calls `DiffState::set_mode` on the panel and every live card state, and saves the preference through `update_prefs`, like `turn_diff_width`.
- **Compact density** (quick panel): cards always use unified, because a split view at that width is unreadable. The panel is not shown there.

### D7. Fill and theme

- **Fill.** The component paints from `cx.theme()`. `crate::theme::apply` already installs the app palette into the kit theme, so colours match.
- **One fill per card.** The task 1 spike checks whether `Diff` paints a background over its rows.
  - If it does, the card and panel give the element a transparent background through its `Styled` refinement.
  - If the component offers no way to drop it, the spike records the gap and the quick-panel card uses the component as is, with the material check done visually (task 4.4).

### D8. Web build

- `background_spawn` runs on the single browser thread. Preparation is per hunk side, so it interleaves with frames but competes with them.
- The size limits in D5 bound the worst case. Task 5.2 checks a 20000-line turn in the web build.

## Risks / Trade-offs

- **[The component's look differs from the current cards: header layout, signs, hunk separators]** → Use `change_indicator(Bars)` or `Signs` and `hunk_separator(Simple)` to stay close to today's look. The spike picks the settings, and screenshots are reviewed (task 4.4).
- **[Nested scrolling inside the virtualized transcript]** → Cards already nest a fixed-height `scroll_area`. The component owns its scrolling the same way. The spike confirms that wheel events still reach the transcript once the card's list is at its end.
- **[diffy relocates a hunk to the wrong place in a file with repeated context]** → Composition only replaces per-change sections when every step applies. A wrong relocation can only happen when context lines match elsewhere. The recorded-sequence tests include a repeated-block case, and the risk is accepted.
- **[Kit API drift on a gpui-kit bump]** → The diff module is used through `diff_view.rs` only.

## Migration Plan

- There is no data migration. `Prefs` gains an optional field. Older preference files load with `#[serde(default)]`.
- **Rollback** is reverting the change. Older builds ignore the `diff_layout` field, because `Prefs` (`src/store.rs`) does not deny unknown fields.
