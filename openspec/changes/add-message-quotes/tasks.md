# Tasks

All paths are relative to `crates/querymt-gpui`. Tests run with
`cargo nextest run -p querymt-gpui --bins -E 'test(/<name>/)'` (the bin-target tests, as `cargo t-gpui` runs them).
Scenarios are `desktop-message-quotes / <Scenario name>`.

## 1. Prompt format and pending quotes in the store

- [x] 1.1 Add `src/session/quotes.rs` with `PendingQuote { id, text, comment }` and `compose_prompt(text, &[PendingQuote]) -> String` (design D1: typed text first, `> `-prefixed lines, `>` for empty lines, the trimmed comment after a blank line, parts separated by one blank line, blank comments dropped). Covers "Typed text with a plain and a commented quote" and "Send only quotes". Verify with unit tests `typed_text_with_a_plain_and_a_commented_quote` and `send_only_quotes` (exact strings from the scenarios), plus `an_empty_line_in_a_quote_keeps_the_quote_open` and `a_blank_comment_is_no_comment`.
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

## 3. Count pill and quotes list

- [x] 3.1 Add `quotes_bubble` and `quotes_panel` to `src/ui/session_view/body.rs`, next to `waiting_bubble` and `waiting_panel` (design D6). Each row shows the quote clamped to three lines, its comment `Textarea`, `kit::copy_button` and remove. Add `ChromeState::quotes_open`, with one list open at a time and `close_popover` closing it. Give the elements `debug_selector`s (`quotes-bubble`, `quotes-panel`, `quote-row-<id>`, `quote-copy-<id>`, `quote-rm-<id>`, `quote-comment-<id>`). Covers:
  - "Count of pending quotes";
  - "No pending quotes, no pill";
  - "List rows in the order added";
  - "Copy a pending quote" (clipboard holds `> A\n\nYes`);
  - "Remove a pending quote";
  - "Removing the last quote closes the list";
  - "One dock list at a time".

  Verify with pane tests of the same names in snake_case in `quotes_tests.rs`.
- [x] 3.2 Keep each comment in a pane-owned `TextareaState` per quote id, written to the store on change, with Escape returning focus to the composer. Covers "Typing a comment leaves the draft alone". Verify with `typing_a_comment_leaves_the_draft_alone`: type into `quote-comment-<id>`, then assert the store's comment and the unchanged composer value.

## 4. Floating Quote pill

- [x] 4.1 Mark agent replies as quotable (`items::agent_message` -> `KeptMarkdown`, with the session key). In `Kept`, track per frame the views with a selection, including `selectable` blocks as non-quotable. Draw the pill from the view that holds the end, per design D4: `deferred(anchored())` at the end's caret box, `keep_text_selection`, hidden while `is_selecting`. Covers:
  - "Selecting part of a reply shows the Quote button";
  - "No Quote button while dragging";
  - "No Quote button for a user message";
  - "Quote button goes with the selection".

  Verify with tests in `src/ui/md.rs`'s selection test module (`open_doc`-style rig with a quotable view and a plain one): `selecting_part_of_a_reply_shows_the_quote_button` (the `quote-pill` bounds sit below the selection's last line), `no_quote_button_while_dragging` (mouse down and move without up), `no_quote_button_for_a_user_message`, `quote_button_goes_with_the_selection`, and `a_selection_ending_in_a_tool_card_shows_no_quote_button`.

  Result: implemented with two departures from the plan above.
  - **Selection end.** `Kept` does not rebuild per-frame ranges. It records the quotable view the left button was last released in, clearing it on every left press (capture listeners on the view's wrapper). That view holds the end of the selection, and a release anywhere else (user message, tool card, blank space) leaves none, so `selectable` blocks need no tracking.
  - **Caret box.** A quotable view's state is made hit-testable (`set_hit_testable(true)`): `bounds_for_source_offset` returns nothing otherwise.

  The tests live in `src/ui/session_view/quotes_tests.rs` on a real pane, because a quotable view quotes into a pane. They are `selecting_part_of_a_reply_shows_the_quote_button`, `no_quote_button_while_dragging`, `no_quote_button_for_a_user_message`, `quote_button_goes_with_the_selection` and `a_selection_ending_outside_a_reply_shows_no_quote_button`. The last one ends the drag in the user message above, since the fixture has no tool card. All pass.
- [x] 4.2 Add the tooltip `kit::tip_with_stroke("Quote without comment", "alt")` (design D4) and check that `Keystroke::parse("alt")` gives a modifier-only hint. If it does not, build the `Kbd` from `Modifiers::alt()`. Covers "Tooltip on the Quote button". Verify with `tooltip_on_the_quote_button`, which hovers the pill and asserts the tooltip text and the Alt hint ("⌥" with the mac platform flag, "Alt" otherwise).

  Result:
  - **Hint.** `Keystroke::parse("alt")` formats as "Alt" ("⌥" on macOS); the unit test `the_tooltip_hint_is_alt_alone` checks it.
  - **Tooltip.** Its text and hint are checked on film still 129 (7.2) rather than by a hover test: the tests have no way to read a tooltip's text.
  - **Kbd format.** `Kbd::format` follows the build target, so the web build on a Mac also shows "Alt".
- [x] 4.3 Handle the click (design D4): without Alt, add the quote, open the list and focus the comment. With Alt, only add it. Both then clear the selection. Hide the pill in read-only sessions. Covers "Click on the Quote button", "Alt+click on the Quote button" and "Read-only session" (pill part). Verify with pane tests `click_on_the_quote_button` (store text equals `TextSelection::selected_text` trimmed, `quotes-panel` shown, comment focused), `alt_click_on_the_quote_button` (count 1, no panel, focus unchanged) and `read_only_session_offers_no_quote_pill`.

  Result: pressing the pill moved the focus to an ancestor, so the pill's mouse down calls `prevent_default` and stops propagation; Alt+click now leaves the focus where it was. All three tests pass.

## 5. Context menu

- [x] 5.1 Pass a `QuoteTarget` to `text_menu::open` from quotable views (design D5). Insert "Quote" and "Quote with comment" after "Copy". Covers:
  - "Context menu on a selected reply";
  - "Quote from the context menu";
  - "Quote with comment from the context menu";
  - "Context menu without a reply selection";
  - "Read-only session" (menu part).

  Verify with tests next to `select_all_then_copy` in `src/ui/md.rs`: `context_menu_on_a_selected_reply` (item labels in order), `quote_from_the_context_menu`, `quote_with_comment_from_the_context_menu`, `context_menu_without_a_reply_selection` and `read_only_session_menu_has_no_quote_items`. `select_all_then_copy` must pass unchanged. It picks items by index, so check it still picks Copy and Select all in a non-quotable view.

  Result: the tests live in `quotes_tests.rs` on a real pane, for the reason given in 4.1. They check the order by picking items by position: 1 Copy, 2 Quote, 3 Quote with comment, 4 Select all; without Quote items, 2 is Select all. `select_all_then_copy` and the other `ui::md` tests pass unchanged.

## 6. Transcript, quick panel, web

- [x] 6.1 Cover "Own message with a quote" by adding a session golden case to `src/session/golden.rs` / `tests/golden/session/`: a user message whose text is `compose_prompt` output, echoed by the agent and replayed from a load. Add a render test `own_message_with_a_quote` that asserts the user message's Markdown view contains a blockquote element. Verify with `cargo nextest run -p querymt-gpui --bins -E 'test(/golden|own_message_with_a_quote/)'`, and review the new golden file (`UPDATE_GOLDEN=1` once).

  Result:
  - **Golden case.** "quotes: a prompt with a quote keeps its text" feeds the optimistic prompt, the agent's echo and a reload. `tests/golden/session/quotes-a-prompt-with-a-quote-keeps-its-text.txt` holds one user row with the whole text. No other golden file changed.
  - **Render test.** `own_message_with_a_quote` checks the rendered user message: it has the typed text, the quote and the comment, and no `>`, so the quote was parsed as a blockquote.
- [x] 6.2 Cover "Same session in the quick panel": add a quote to session A in the main pane, show A in the quick panel, and assert its `quotes-bubble` count is 1. This is a desktop-only quick test (`src/quick/tests.rs`), named `same_session_in_the_quick_panel_shows_its_quotes`.
- [ ] 6.3 Cover "Quote in the browser". `cargo check -p querymt-gpui --target wasm32-unknown-unknown` must succeed with no new warnings, and `web/build.sh --release` must pass its artifact check. Then check by hand in a browser: select reply text with the mouse, click the pill, add a comment, Alt+click a second selection, copy a row, send. Record the result under this task.

  Result:
  - **wasm check.** `cargo check -p querymt-gpui --target wasm32-unknown-unknown --bins` succeeds. Its one warning (`round_ends` in `src/ui/segment_bar.rs`) predates this change.
  - **Release build.** `web/build.sh --release` succeeds, and its artifacts are there: `dist/index.html`, `querymt_gpui.js`, and a 22 MB `querymt_gpui_bg.wasm` that starts with the wasm magic bytes.
  - **Not done yet:** the check by hand in a browser.

## 7. Film previews

- [x] 7.1 Extend the film scene format (`src/film/scene.rs` `RawStep`/`Action` and the runner) with `drag = { from, to }`, `right_click = <target>` and `alt = true` on `click` (design D9). Validation must reject `alt` on a step that is not a click. Verify with scene unit tests `a_drag_step_parses_and_validates`, `right_click_takes_a_target` and `alt_only_goes_with_click`, plus the existing scene tests unchanged.

  Result:
  - **Drag.** A drag sends raw mouse move, down, move and up events, drawing a frame after each: a drag hit-tests what the last frame painted.
  - **Alt.** An Alt click on an element id is sent as raw events at the element's centre, because the id click carries no modifiers.
  - **Tests.** The `film::` tests (53) pass.
- [x] 7.2 Add `film/scenes/message-quotes.toml`, a fixture session with a streamed reply. It drags across one sentence, hovers the pill (still: pill and tooltip), clicks it and types a comment, drags a second sentence and Alt+clicks, right-clicks a third selection (still: menu with Quote items), then opens the quotes list (still: list with one commented and one plain quote). Verify by running `QMT_FILM_SCENE=crates/querymt-gpui/film/scenes/message-quotes.toml cargo nextest run -p querymt-gpui --bins --run-ignored only -E 'test(=film::film_scene)' --no-capture` and reviewing the three `still-<frame>.png` files in light and dark (`theme`). Record the frames under this task. This is a manual review; the film test is ignored in CI.

  Result:
  - **Scene order.** The steps differ from the order planned above. It Alt+clicks the first selection, clicks the second and types its comment, so the list then shows one plain and one commented quote. Escape closes the list before the right click.
  - **Clicking the pill.** The plain click on the pill is a click at its point: the film's click by element id did not reach it, while raw clicks (the Alt+click, and the tests' clicks) do.
  - **Stills.** Frame 129 shows the pill and its tooltip "Quote without comment · Alt". Frame 210 shows the list with a plain and a commented quote and the count pill at 2. Frame 258 shows the text menu with Copy, Quote, Quote with comment and Select all. All three were reviewed in dark and light (a light copy of the scene was filmed from `/tmp`).

## 8. Docs and integration checks

- [x] 8.1 Document quoting in `knowledge/ui.md`: the pill, the menu items, the dock pill and list, the prompt format (D1) and where quotes live (D3). Then run `cargo run -p querymt-agent --example repository_knowledge -- --root . check` from the repository root. Re-acknowledge only the records it flags, and the check must exit 0.

  Result:
  - **ui.md.** A "Quoting agent replies" section was added. The `ComposerState` and `ChromeState` rows and the Files table now cover the new files.
  - **development.md.** It documents the `drag`, `right_click` and `alt` film steps.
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
