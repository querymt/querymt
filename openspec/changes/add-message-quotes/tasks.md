# Tasks

All paths are relative to `crates/querymt-gpui`. Tests run with
`cargo nextest run -p querymt-gpui --bins -E 'test(/<name>/)'` (the bin-target tests, as `cargo t-gpui` runs them).
Scenarios are `desktop-message-quotes / <Scenario name>`.

## 1. Prompt format and pending quotes in the store

- [x] 1.1 Add `src/session/quotes.rs` with `PendingQuote { id, text, comment }` and `compose_prompt(text, &[PendingQuote]) -> String` (design D1: quotes first, then `---` and the typed text; `> `-prefixed lines, `>` for empty lines, the trimmed comment after a blank line, parts separated by one blank line, blank comments dropped). Covers "Typed text with a plain and a commented quote" and "Send only quotes". Verify with unit tests `typed_text_with_a_plain_and_a_commented_quote` and `send_only_quotes` (exact strings from the scenarios), plus `no_quotes_no_rule`, `an_empty_line_in_a_quote_keeps_the_quote_open` and `a_blank_comment_is_no_comment`.

  Result: on the owner's review the order became quotes first, then a `---` rule and the typed text (it was typed text first); the tests pin the new strings.
- [x] 1.2 Add the per-session quote map to `AgentsStore` (design D3): `add_quote`, `set_quote_comment`, `remove_quote`, `quotes`, `take_quotes`. Drop a session's entry when the session is deleted. Verify with store unit tests `quotes_are_kept_per_session` (add to A, read B empty, read A) and `deleting_a_session_drops_its_quotes`.

## 2. Sending

- [x] 2.1 In `SessionPane::send_session_prompt_as` (`src/ui/session_view/composer.rs`), follow design D7: count quotes in the empty check, leave quotes out of recognised commands, compose after `readiness`, and `take_quotes` when the composer is cleared. In `composer_actions` and the split-send condition, use `has_draft || has_quotes`. Add a pane test module `src/ui/session_view/quotes_tests.rs` with a rig like `split_send_tests::rig` that records the agent's requests. Covers:
  - "Typed text with a plain and a commented quote" (through the pane: the `session/prompt` text);
  - "Attachments go with quotes";
  - "Send only quotes" (send button enabled, send keys send);
  - "Quotes cleared after sending";
  - "Refused send keeps quotes" (agent disconnected);
  - "Command sent without quotes";
  - "Steer with quotes" (running rig: the `_querymt/session/steer` text and the waiting row's text).

  Verify with tests of the same names in snake_case (`typed_text_with_a_plain_and_a_commented_quote_is_sent`, `attachments_go_with_quotes`, `send_only_quotes_from_the_composer`, `quotes_cleared_after_sending`, `refused_send_keeps_quotes`, `command_sent_without_quotes`, `steer_with_quotes`). Then confirm that `split_send_tests` still passes unchanged.
- [x] 2.2 Cover "Switching sessions keeps quotes with their session": open A, add a quote, open B, send, then open A again. Assert B's prompt text has no quote and A's count is 1. Verify with `switching_sessions_keeps_quotes_with_their_session`.

## 3. Quote count and quotes list

- [x] 3.1 Add `quotes_bubble` and `quotes_panel` to `src/ui/session_view/body.rs`, next to `waiting_bubble` and `waiting_panel` (design D6). Each row shows the quote clamped to three lines, its comment `Textarea`, `kit::copy_button` and remove. Add `ChromeState::quotes_open`, with one list open at a time and `close_popover` closing it. Give the elements `debug_selector`s (`quotes-bubble`, `quotes-panel`, `quote-row-<id>`, `quote-copy-<id>`, `quote-rm-<id>`, `quote-comment-<id>`). Covers:
  - "Count of pending quotes";
  - "No pending quotes, no count";
  - "List rows in the order added";
  - "Copy a pending quote" (clipboard holds `> A\n\nYes`);
  - "Remove a pending quote";
  - "Removing the last quote closes the list";
  - "One dock list at a time".

  Verify with pane tests of the same names in snake_case in `quotes_tests.rs`.
- [x] 3.2 Keep each comment in a pane-owned `TextareaState` per quote id, written to the store on change, with Escape returning focus to the composer. Covers "Typing a comment leaves the draft alone". Verify with `typing_a_comment_leaves_the_draft_alone`: type into `quote-comment-<id>`, then assert the store's comment and the unchanged composer value.

## 4. Quotable messages

- [x] 4.1 Mark agent replies and user messages as quotable (`items::agent_message` and the user message -> `KeptMarkdown::quotable`, with the pane, while the session takes prompts). `Kept` records the quotable view the left button was last released in and clears it on every left press (design D4). Covers "Selecting part of a reply" (no floating control). Verify with `context_menu_on_a_selected_reply`, which also asserts that no `quote-pill` exists.

  Result: a floating Quote pill, its tooltip with the Alt hint and Alt+click were built first and then removed on the owner's review, together with the menu's "Quote with comment" (design D4, D5). The film's `alt` step went with them. On the next review, user messages became quotable too ("that's just text").

## 5. Text menu

- [x] 5.1 Pass the pane to `text_menu::open` from the quotable view that holds the end of the selection (design D5). With a non-blank selection the menu is Copy, Select all, Quote; Quote adds a pending quote without a comment and clears the selection. Covers:
  - "Text menu on a selected reply";
  - "Quote from the user's own message";
  - "Text menu without a selection";
  - "Selection ending outside a message";
  - "Quote from the text menu";
  - "Read-only session".

  Verify with these tests in `src/ui/session_view/quotes_tests.rs`, on a real pane because a quotable view quotes into a pane:
  - `context_menu_on_a_selected_reply` (1 Copy, 2 Select all);
  - `quote_from_the_context_menu` (3 Quote: one pending quote, count 1, list closed, selection cleared);
  - `quote_from_a_user_message`;
  - `context_menu_without_a_selection`;
  - `a_selection_ending_outside_a_message_has_no_quote_item` (the drag ends in the empty transcript);
  - `read_only_session_menu_has_no_quote_item`.

  Where the menu has no Quote, a third pick wraps round to Copy and adds no quote. `select_all_then_copy` and the other `ui::md` tests must pass unchanged.

  Result: all pass.

## 6. Transcript, quick panel, web

- [x] 6.1 Cover "Own message with a quote" by adding a session golden case to `src/session/golden.rs` / `tests/golden/session/`: a user message whose text is `compose_prompt` output, echoed by the agent and replayed from a load. Add a render test `own_message_with_a_quote` that asserts the user message's Markdown view contains a blockquote element. Verify with `cargo nextest run -p querymt-gpui --bins -E 'test(/golden|own_message_with_a_quote/)'`, and review the new golden file (`UPDATE_GOLDEN=1` once).

  Result:
  - **Golden case.** "quotes: a prompt with a quote keeps its text" feeds the optimistic prompt, the agent's echo and a reload. `tests/golden/session/quotes-a-prompt-with-a-quote-keeps-its-text.txt` holds one user row with the whole text. No other golden file changed.
  - **Render test.** `own_message_with_a_quote` checks the rendered user message: it has the quote, the comment and then the typed text, and neither `>` nor `---`, so the quote is a blockquote and the rule is drawn.
- [x] 6.2 Cover "Same session in the quick panel": add a quote to session A in the main pane, show A in the quick panel, and assert its `quotes-bubble` count is 1. This is a desktop-only quick test (`src/quick/tests.rs`), named `same_session_in_the_quick_panel_shows_its_quotes`.
- [ ] 6.3 Cover "Quote in the browser". `cargo check -p querymt-gpui --target wasm32-unknown-unknown` must succeed with no new warnings, and `web/build.sh --release` must pass its artifact check. Then check by hand in a browser: select reply text with the mouse, pick Quote in the text menu, open the list and add a comment, copy a row, send. Record the result under this task.

  Result:
  - **wasm check.** `cargo check -p querymt-gpui --target wasm32-unknown-unknown --bins` succeeds. Its one warning (`round_ends` in `src/ui/segment_bar.rs`) predates this change.
  - **Release build.** `web/build.sh --release` succeeds, and its artifacts are there: `dist/index.html`, `querymt_gpui.js`, and a 22 MB `querymt_gpui_bg.wasm` that starts with the wasm magic bytes.
  - **Not done yet:** the check by hand in a browser.

## 7. Film previews

- [x] 7.1 Extend the film scene format (`src/film/scene.rs` `RawStep`/`Action` and the runner) with `drag = { from, to }` and `right_click = <target>` (design D9). Verify with scene unit tests `a_drag_step_parses_and_validates` and `right_click_takes_a_target`, plus the existing scene tests unchanged.

  Result:
  - **Drag.** A drag sends raw mouse move, down, move and up events, drawing a frame after each: a drag hit-tests what the last frame painted.
  - **Tests.** The `film::` tests (53) pass.
- [x] 7.2 Add `film/scenes/message-quotes.toml`, a fixture session with a streamed reply. It drags across one sentence and right-clicks it (still: the text menu with Quote) and picks Quote; does the same with a second sentence; opens the list from the quote count and types a comment on the first quote (still: list with one commented and one plain quote), then types a message and sends it (still: the sent message, quotes first, then a rule and the typed text). Verify by running `QMT_FILM_SCENE=crates/querymt-gpui/film/scenes/message-quotes.toml cargo nextest run -p querymt-gpui --bins --run-ignored only -E 'test(=film::film_scene)' --no-capture` and reviewing the three `still-<frame>.png` files in light and dark (`theme`). Record the frames under this task. This is a manual review; the film test is ignored in CI.

  Result:
  - **Clicks.** The menu items are picked with the keyboard (down, enter). The quote count and the comment field are clicked at their points: they have no test ids.
  - **Stills.** Frame 120 shows the text menu with Copy, Select all and Quote. Frame 240 shows the list with the first quote commented and the second plain, and the quote count at 2. Frame 300 shows the sent message: both quotes, the first with its comment, then a rule and the typed text. All three were reviewed in dark and light (a light copy of the scene was filmed from `/tmp`).

## 8. Docs and integration checks

- [x] 8.1 Document quoting in `knowledge/ui.md`: the text menu's Quote, the quote count and list, the prompt format (D1) and where quotes live (D3). Then run `cargo run -p querymt-agent --example repository_knowledge -- --root . check` from the repository root. Re-acknowledge only the records it flags, and the check must exit 0.

  Result:
  - **ui.md.** A "Quoting agent replies" section was added. The `ComposerState` and `ChromeState` rows and the Files table now cover the new files.
  - **development.md.** It documents the `drag` and `right_click` film steps.
  - **README.md.** The `store.rs` row now names the pending quotes.
  - **Knowledge check.** It flagged 39 records whose sources or text this change touched (README 9, agent-connection 5, development 1, sessions 1, ui 23). After a read for accuracy, exactly those were re-acknowledged; the check then reports "ok: no findings" (exit 0).
- [x] 8.2 Run `cargo check -p querymt-gpui`, then `cargo t-gpui`, then `cargo fmt -p querymt-gpui -- --check`, then `cargo cl-gpui`. Record the pass/fail/skip counts here. No other package changes, so no downstream packages need testing (`querymt-gpui` has no dependents).

  Result (Linux, nix devShell):
  - `cargo nextest run -p querymt-gpui --bins`: 1867 passed, 10 skipped (the ignored film tests).
  - `cargo fmt --all -- --check`: clean.
  - `cargo clippy -p querymt-gpui --all-targets -- -D warnings`: clean.
  - wasm check: as in 6.3.
- [ ] 8.3 Check by hand on macOS against a live agent: the scenarios of groups 3–5 with a long reply, a selection scrolled half out of view, and a steer while running. Record the result here.
- [x] 8.4 Run `openspec validate add-message-quotes --strict`, which must report the change valid.

  Result: "Change 'add-message-quotes' is valid".
