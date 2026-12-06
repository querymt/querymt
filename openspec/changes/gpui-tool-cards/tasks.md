# Tasks

## Verification commands

Run these from the repository root, in the Nix devShell:

- **Check:** `cargo check -p querymt-gpui`
- **Focused tests:** `cargo t-gpui -E 'test(/<name>/)'`, which is `cargo nextest run -p querymt-gpui --bins`.
- **Format:** `cargo fmt -p querymt-gpui -- --check`
- **Clippy:** `cargo cl-gpui`
- **Web build:** `RUSTC_BOOTSTRAP=1 cargo build --locked -p querymt-gpui --bin querymt-gpui --target wasm32-unknown-unknown`, or `crates/querymt-gpui/web/build.sh`.

Prerequisite: `gpui-diff-viewer` is applied, because the patch view and card state cache come from it.

Scenario references have the form `<capability> / <Scenario name>`. Each test is named after its scenario in snake_case. Session-layer tests are plain `#[test]`; UI tests are `#[gpui_kit::test]` through the production `SessionPane`.

## 1. Dependency and spike (no behaviour)

- [x] 1.1 Add `anstyle-parse = "1"` to `crates/querymt-gpui/Cargo.toml` `[dependencies]`. Verify `cargo check -p querymt-gpui` and the web build. `querymt-gpui` is a hakari exclude, so `cargo hakari verify` is unchanged.
- [x] 1.2 Spike gpui-kit `description_list`, `table`, `tree`, `badge` and `alert` inside an attached tool card. Record in design.md D3/D7 whether each can hold block values and paints no own fill inside a card, or which fallback is used.

## 2. Session layer: result and argument views (UI-free)

- [x] 2.1 Add `src/session/ansi.rs` (design D4), with tests on the `StyledText` output:
  - `desktop-tool-results / Coloured error word`: `coloured_error_word`
  - `desktop-tool-results / Progress line collapses`: `progress_line_collapses`
  - `desktop-tool-results / Cursor sequences are dropped`: `cursor_sequences_are_dropped`
- [x] 2.2 Add `src/session/result_view.rs` with `ResultView::of` (design D1/D6/D7/D9): shell envelope, JSON, patch through `diffy::patch_set::PatchSet`, search (search_text and find_references formats), paths (glob and ls), and text. Add the input bounds and a test counter. Tests on the derived variant and data:
  - `desktop-tool-results / MCP tool returning a JSON object`: `mcp_tool_returning_a_json_object`
  - `desktop-tool-results / Search kind with grep-style output`: `search_kind_with_grep_style_output`
  - `desktop-tool-results / Unrecognised text stays text`: `unrecognised_text_stays_text`, plus near-miss log lines with `12:` prefixes that must stay text
  - `desktop-tool-results / Two files with matches and context`: `two_files_with_matches_and_context`
  - `desktop-tool-results / Truncated search`: `truncated_search`
  - `desktop-tool-results / glob result`: `glob_result`, plus an `ls` tree case
  - `desktop-tool-results / git diff output`: `git_diff_output`
- [x] 2.3 Replace `OutputFacts` with `ResultView::Shell` in `ToolCall::set_output`, holding stdout and stderr runs, exit, preview and counts. Keep `exit_code()` and `command()`. Tests:
  - `desktop-tool-results / Failed build preview`: `failed_build_preview` (the preview text)
  - `desktop-tool-results / Copy shell output`: `copy_shell_output` (copy text is stdout then stderr, without escapes)
- [x] 2.4 Add `ArgsView::of` (design D3), computed in `projection.rs` where `input` is set. Tests:
  - `desktop-tool-results / Mixed arguments`: `mixed_arguments`
  - `desktop-tool-results / No arguments`: `no_arguments`
- [x] 2.5 Run `cargo t-gpui -E 'test(/result_view|ansi|mixed_arguments|no_arguments|copy_shell_output|failed_build_preview/)'` and the golden test (`cargo t-gpui -E 'test(/golden/)'`). Tool rows must be unchanged at this point.

## 3. Tool cards in the transcript

- [x] 3.1 Replace `tool_content` with `tool_card` dispatch (design D2): the failed error block first, `ArgsView` rows, then the presenter per `ResultView`. UI tests:
  - `desktop-tool-results / Failed MCP call`: `failed_mcp_call`
  - `desktop-tool-results / Mixed arguments`: extend with a rendered-row assertion, `mixed_arguments_rows` (the arguments section is drawn and its rows come from `ToolCall::args()`; the test window cannot read drawn text, DEV-9)
- [x] 3.2 Add the JSON presenters (design D7): `description_list` for flat objects, highlighted JSON, and a `Tree` with `SessionPane.result_trees` for large JSON. UI tests:
  - `desktop-tool-results / Flat object as labelled values`: `flat_object_as_labelled_values`
  - `desktop-tool-results / Nested JSON is coloured`: `nested_json_is_coloured` (the card draws the JSON text block through `HighlightedLines("json")`, and `highlight_code("json", …)` colours the key; drawn colours are not read back, DEV-9)
  - `desktop-tool-results / Large JSON as a tree`: `large_json_as_a_tree`
- [x] 3.3 Add the search hits presenter, with language colours and literal query highlight. UI tests:
  - `desktop-tool-results / Two files with matches and context`: `search_hits_render_grouped`
  - `desktop-tool-results / Literal query highlighted`: `literal_query_highlighted`
- [x] 3.4 Add the path list presenter (glob flat, ls indented) and the patch presenter through the `gpui-diff-viewer` card. UI tests:
  - `desktop-tool-results / glob result`: `glob_result_renders_icons`
  - `desktop-tool-results / git diff output`: `git_diff_output_renders_diff`
- [x] 3.5 Redesign the shell card (design D5): header chip, collapsed preview, bash-coloured command with copy and workdir, `tail_clipped` with "N earlier lines", the stderr gutter, and a footer with counts, wrap and copy. UI tests:
  - `desktop-tool-results / Failed command`: `failed_command`
  - `desktop-tool-results / Successful command`: `successful_command`
  - `desktop-tool-results / Failed build preview`: `failed_build_preview_row`
  - `desktop-tool-results / Copy the command`: `copy_the_command`
  - `desktop-tool-results / Different working directory`: `different_working_directory`
  - `desktop-tool-results / Long test output`: `long_test_output`
  - `desktop-tool-results / Warnings on stderr of a successful command`: `warnings_on_stderr_of_a_successful_command`
  - `desktop-tool-results / Failed command keeps stdout readable`: `failed_command_keeps_stdout_readable`
  - `desktop-tool-results / Copy shell output`: `copy_shell_output_button` (the clipboard after clicking)
- [x] 3.6 Render ANSI runs with theme-mapped colours in shell and text presenters. UI test: `desktop-tool-results / Coloured error word`, `coloured_error_word_renders_red` (`ansi_color` maps the run's colour to `p.danger`; drawn colours are not read back, DEV-9).
- [x] 3.7 Prove prepare-once: `desktop-tool-results / Scrolling past a large search result`, `scrolling_past_a_large_search_result` (the `ResultView::of` counter stays at 1 across transcript scroll steps).
- [x] 3.8 Update the existing `session_view.rs` tests that asserted the "Parameters"/"Result" dump or the merged shell text. Verify the whole `cargo t-gpui` passes.

## 4. `/worktree` reply cards

- [x] 4.1 Add `src/session/worktree_reply.rs` (design D8), a lenient decoder per subcommand. Add `reply` to `ItemKind::Command`, set in `projection.rs`. Session tests on real-shaped JSON built like the `ops.rs` responses:
  - `desktop-worktree-replies / Two workspaces`: `two_workspaces`
  - `desktop-worktree-replies / No workspaces`: `no_workspaces`
  - `desktop-worktree-replies / Dirty worktree`: `dirty_worktree`
  - `desktop-worktree-replies / Clean worktree`: `clean_worktree`
  - `desktop-worktree-replies / Result with changes`: `result_with_changes`
  - `desktop-worktree-replies / Integration warning`: `integration_warning`
  - `desktop-worktree-replies / Merge outcome`: `merge_outcome`
  - `desktop-worktree-replies / Remove reply`: `remove_reply`
  - `desktop-worktree-replies / Unknown subcommand reply`: `unknown_subcommand_reply`
- [x] 4.2 Render `reply` in `render_command`: table, badges and file lists, result entries with `Alert` warnings, summary list, and JSON fallback. Colour the JSON output of other commands. UI tests:
  - `desktop-worktree-replies / Two workspaces`: `two_workspaces_table`
  - `desktop-worktree-replies / Refused command keeps its message`: `refused_command_keeps_its_message`
  - `desktop-worktree-replies / Copy a status card`: `copy_a_status_card`
  - `slash-commands / JSON reply of another command is coloured`: `json_reply_of_another_command_is_coloured`
- [x] 4.3 Update the projection tests for the modified requirement, keeping their names and asserting the new `reply`:
  - `slash-commands / Worktree list and its output`: `worktree_list_and_its_output`
  - `slash-commands / Refused command`: `refused_command`
  - `slash-commands / Reply stored by the agent survives a reload`: `reply_stored_by_the_agent_survives_a_reload`
  - `slash-commands / Reply the agent does not store is gone after a reload`: `reply_the_agent_does_not_store_is_gone_after_a_reload`
  - `slash-commands / Compact on an empty conversation`: `compact_on_an_empty_conversation`
  - `desktop-worktree-replies / Publish after reload`: `publish_after_reload` (the replayed durable reply decodes to the same `WorktreeReply` as live)
- [x] 4.4 Regenerate the golden files with `UPDATE_GOLDEN=1 cargo t-gpui -E 'test(/golden/)'`. Review that only `tests/golden/session/commands-*` changed. Add a golden case with a real-shaped `/worktree list` reply. Rerun without `UPDATE_GOLDEN` to confirm.

## 5. Docs, web build and integration

- [x] 5.1 Update `crates/querymt-gpui/knowledge/ui.md`:
  - "Transcript rendering" and "Command rows": result views, presenters, ANSI handling, worktree cards;
  - `knowledge/sessions.md`: `ResultView` and `WorktreeReply` derived once in the session layer.

  Verify the cited paths exist.
- [ ] 5.2 Manual check of `desktop-tool-results / Search card in the web build`, which cannot be tested automatically: build the web app, serve it against `qmtcode --dashboard`, open a session with search, shell (with coloured output) and `/worktree status` rows, and confirm they render as on desktop. Record the result in the PR description.
- [ ] 5.3 Visual check, which cannot be fully automated: dark and light themes, and the quick panel over a material ("One fill per card") for the shell, JSON, search and worktree cards. Record screenshots in the PR description.
- [x] 5.4 Run the full `cargo t-gpui`, `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui` and the web build.
- [x] 5.5 Downstream: `cargo tree -i querymt-gpui --workspace --depth 1` shows no library dependents, and `cargo t-agent --no-run` builds.
- [x] 5.6 Run `openspec validate gpui-tool-cards --strict`.
