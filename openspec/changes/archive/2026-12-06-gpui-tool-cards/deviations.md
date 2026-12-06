# Deviations

## DEV-1: `ResultView::of` takes `failed`, not `input`
- Ref: design.md D1, tasks 2.2
- Planned: `ResultView::of(name, kind, input, text)`.
- Implemented: `ResultView::of(name, kind, failed, text)`. Nothing in detection reads the arguments (the literal query is read from `call.input` by the search card), and a failed call must show its error as text whatever the text looks like (spec "Failed calls lead with the error"), so the call's failed state is the useful input.
- Why: the arguments are not needed to choose a shape; `failed` is.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: `failed` is what detection needs; no spec or design decision depends on `input`. design.md D1 updated to `of(name, kind, failed, text)`.

## DEV-2: State and kind badges use the app's chips, not the kit `Badge`
- Ref: design.md D8, task 1.2
- Planned: `badge`s for dirty/clean, registered, checkout present, and change kinds.
- Implemented: `kit::tone_chip` / `kit::chip` (the app's pills, already used for the exit chip).
- Why: gpui-component 0.12 `Badge` is a count/dot decoration that wraps another element, not a text pill. See the spike notes in design.md.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: gpui-component 0.12 `Badge` is a count/dot decoration; the app's chips render the spec's badges as text pills. design.md D8 updated.

## DEV-3: `ls` output is parsed in its real `N name` form
- Ref: design.md D6 ("entries indented by depth")
- Planned: depth from indentation.
- Implemented: depth from the numeric prefix the tool prints (`0 src/`, `1 main.rs`), as `ls.rs` `format_tree` writes it; the root line and `(N entries[, truncated])` are kept.
- Why: the design text described the format loosely; the tool output is the contract.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The `ls` tool's real output is the contract; design.md Context and D6 updated to the `N name` form.

## DEV-4: `ItemKind::Command.reply` is also set for JSON replies of other commands
- Ref: design.md D8, spec slash-commands "JSON reply of another command is coloured"
- Planned: `reply` set for `/worktree` only; other JSON output coloured.
- Implemented: `reply` is `Some(WorktreeReply::Json(..))` for any other successful command whose reply is a JSON object or array (`WorktreeReply::json`), so "coloured JSON" is decided once in the projection, not parsed per frame.
- Why: prepare-once; avoids a second field.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Satisfies slash-commands "JSON reply of another command is coloured" and keeps the decision in the projection (prepare-once). design.md D8 Storage updated.

## DEV-5: Shell output wrap defaults to off; `wrap:<id>` means wrapped
- Ref: design.md D5
- Planned: a wrap toggle keyed `wrap:<id>`, default not stated.
- Implemented: default unwrapped (horizontal scroll, as a terminal); the key present means wrapped. The command itself is always wrapped.
- Why: terminal fidelity for long cargo/test lines.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D5 left the default open; the spec only requires a toggle. design.md D5 updated.

## DEV-6: A JSON object with only `exit_code` is no longer a shell result
- Ref: design.md D1 (replaces `OutputFacts`)
- Planned: `exit_code()` kept.
- Implemented: the shell envelope is a JSON object with a `stdout` or `stderr` string, as before for the merged text; `exit_code()` now reads the `Shell` view only, so a result `{"exit_code": 1}` without output fields no longer reports an exit code.
- Why: `OutputFacts` read the exit code of any JSON object with the key; no tool produces that shape.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: No tool emits an `exit_code`-only object; the shell spec scenarios all carry stdout/stderr. design.md D1 updated.

## DEV-7: Large JSON tree is built eagerly on expand
- Ref: design.md D7 ("built lazily")
- Planned: tree items built lazily from the `Value`.
- Implemented: the whole tree of `TreeItem`s is built once when the card expands (`sync_result_trees`), with at most 1000 children per container and a "… N more" leaf. The kit `TreeItem` holds its children, so lazy children are not available.
- Why: kit API.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Kit API limitation; the spec (top-level listed, nested collapsed) holds. design.md D7 updated. Reviewer also fixed a stale-tree bug: a call whose result changes now gets a new tree (`result_trees_from`).

## DEV-8: Literal query highlight is off for case-insensitive searches
- Ref: design.md D6
- Planned: highlight when `fixed_strings` or no metacharacters.
- Implemented: the same, and not when `case_insensitive` is true (the exact text would miss matches).
- Why: avoid a partial highlight.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: The spec requires every occurrence of a literal pattern to be marked; turning the mark off contradicted it. Reviewer changed `literal_query`/`occurrences` so a case-insensitive literal search marks matches ignoring ASCII case (test in `literal_query_highlighted`); design.md D6 updated.

## DEV-9: UI tests assert structure, not rendered text or colours
- Ref: tasks 3.1, 3.2, 3.5, specs "Mixed arguments", "Nested JSON is coloured", stderr and exit scenarios
- Planned: rendered-row assertions (`mixed_arguments_rows`), the key colour equal to `highlight_code("json", …)`'s, the stderr mark and normal stdout colour.
- Implemented: the tests exist under the named scenario names but assert through `debug_selector` markers (`tool-args`, `json-text`, `shell-line-stdout`, `stderr-gutter`, `tool-exit-<id>`, `tool-preview-<id>`, `shell-workdir`, …), the clipboard, `expanded` state and the session-layer data. `nested_json_is_coloured` checks that `highlight_code("json", …)` colours the key and that the card draws the JSON text block; it does not read the drawn run colours. `coloured_error_word_renders_red` checks `ansi_color` for the run's colour, not a drawn run. Texts shown in cards (labels, values, `N earlier lines`) are not read back from the window.
- Why: the test window gives bounds of selectors, not the text or colours GPUI draws.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The test window exposes selector bounds, not drawn text or colours; the tests cover the same scenarios through markers, clipboard, state and the colour-mapping functions. tasks.md 3.1, 3.2 and 3.6 updated to state what each test asserts.

## DEV-10: Work is not committed
- Ref: task instructions
- Planned: "Committed work in your worktree".
- Implemented: changes are left uncommitted in the worktree.
- Why: the coder role instructions say the orchestrator commits after review.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Committing is the orchestrator's job; the worktree state is captured as the result commit. No plan change needed.

## DEV-11: Design details that differ from the code (found in the whole-change review)
- Ref: design.md D1, D2, D5
- Planned: shape checks look at the first 64 lines; kind `search` admits path lists; `execute` is always the shell card; a new `tail_clipped(text, cap)` helper.
- Implemented: a shape check stops at the first line that does not fit (any size up to 1 MiB); path lists without a summary need a `glob`/`ls` name (kind `search` only admits search hits without their summary, so a search tool's one-line message is not taken for a path); the shell card is chosen by tool name, and an `execute` result is never parsed into another shape; the tail is a range over the stdout-then-stderr lines with an `earlier_lines` control, no separate helper.
- Reviewer fix in the same area: a shell envelope from a tool without the shell card (an MCP tool) was dropped from the card (`result_card` returned nothing for `Shell`), and when such a call failed its error was not shown. It now draws the shell card's output after the arguments, and a failed call shows stdout then stderr in the error block (`envelope_result_of_another_tool_is_shown`, `failed_envelope_result_leads_with_the_error`).
- Why: the code is the safer classification and the same behaviour; no spec scenario depends on the planned details.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Implementation details only; the spec requirements (kind, name then shape; tail-first output with "N earlier lines"; failed calls lead with the error) hold. design.md D1, D2, D3 and D5 updated to the code.
