# Deviations archive

## DEV-1: Task 2.4 not completed as written
- Ref: tasks.md 2.4
- Planned: the card in the running app (`cargo d-gpui`) with a mocked reply; light and dark, narrow window, quick panel; `gpui-kit-design-guides` checklist; keyboard toggle.
- Implemented: offscreen screenshots of the real `QmtApp` with a mocked reply, light and dark, 1100 and 640 px wide. The review added the keyboard test `section_heading_by_keyboard`. No quick panel, no checklist.
- Why: `cargo d-gpui` cannot inject a reply without running the command, which the task forbids.
- Options: (a) accept the offscreen screenshots and tick 2.4 without the panel and the checklist; (b) accept them in place of the driver, and a coder still captures the quick panel offscreen and walks the checklist. A session prepared with `adopt_for_test`, as in `src/quick/tests.rs`, may do instead of a scripted film-agent reply (not tried).
- Reviewer recommends: (b)
- Decision: arbiter
- Status: accepted

RULING DEV-1: (b) The premise that the quick panel cannot hold a mocked reply is wrong. `show_view` in `src/quick/tests.rs:1115` already puts a session into the panel's pane through `adopt_for_test`, and that session is built by applying `agent_message_chunk` updates, which is how the coder mocked the reply in the main window. So the offscreen screenshots replace the driver, and a coder must still capture the quick panel and go through the design checklist. The keyboard toggle is covered by `section_heading_by_keyboard`. No spec, design decision or test assertion changes.
AMEND tasks.md DEV-1: Replace the first paragraph of 2.4 (the findings below it stay) with: "- [ ] 2.4 Look at the card offscreen instead of with the driver (`cargo d-gpui` cannot show a mocked reply without running the command, see DEV-1). In a temporary ignored test, capture the real `QmtApp` with `HeadlessAppContext::capture_screenshot` and a mocked reply of 85 entries in the proportions of the recorded dry run (10 removed, 40 reconciled, 3 with expired refs that carry `pruned_refs`, 26 `not_integrated`, 6 `unpreserved_content`). Do not run a real collection. Take screenshots in a light and a dark theme, in a narrow window and in the quick panel; for the panel, put the session into the panel's pane through `adopt_for_test`, as `show_view` in `src/quick/tests.rs` does. Check the screenshots item by item against the review checklist of the `gpui-kit-design-guides` skill. `section_heading_by_keyboard` covers the keyboard toggle of a heading. Record the findings under this task. If the quick panel cannot be captured this way, say so here and say what was tried."
Decided by: arbiter
Applied: 2.4 amended, captured (quick panel included), checklist walked and findings recorded; 2.4 ticked.

## DEV-2: The dry-run note has a warning triangle
- Ref: design.md D5; tasks.md 2.1
- Planned: D5 says only the attention reasons use `p.warn` with a `TriangleAlert`, everything else is neutral, `dry run` included. It also says the reply's note uses the existing `note` helper.
- Implemented: the `note` helper, which always draws a `TriangleAlert` in `p.warn`. Every dry run therefore shows a warning triangle under its sections, also when no section needs attention.
- Why: the two statements of D5 contradict each other; the code follows the second.
- Options: (a) keep the helper and name the note as an exception in D5; (b) give `note` a neutral variant (info icon, dim) for this card and say so in D5.
- Reviewer recommends: (b), the note is a caveat of every dry run, so the triangle stops telling the user anything.
- Decision: arbiter
- Status: resolved

RULING DEV-2: (b) The premise is confirmed: `note` (`tool_cards.rs:1848`) always draws a `TriangleAlert` in `p.warn` (`:1883-1887`), and `worktree_gc.rs:70` uses it for every note. D5 is not really contradictory, though: it names the helper for its behaviour ("one line until clicked open") and says that everything except the attention reasons is neutral, so a neutral variant of the same helper satisfies both sentences. Option (a) would change D5's decision by adding an exception, so I rule (b) without the D5 edit, which neither option needs once the note is neutral. The `card-note` selector stays, so `dry_run_report_is_marked` keeps its assertions.
AMEND tasks.md DEV-2: Add a note directly under task 2.1: "Note (DEV-2): the reply's note uses a neutral variant of `note` in `tool_cards.rs`, `IconName::Info` in `p.dim`, with the same one-line toggle, copy button and `card-note` selector. The other callers (`warnings`, `follow_up_note`) keep the `TriangleAlert` in `p.warn`. Verify with `cargo t-gpui -E 'test(/dry_run_report_is_marked|card_note|follow_up/)'` and the full `cargo t-gpui` (source budget)."
Decided by: arbiter
Applied: `neutral_note` beside `note` in `tool_cards.rs`, both over `note_line`; the gc card uses it; note under 2.1; `knowledge/ui.md` updated.

## DEV-3: The quick panel cuts off the top of replies, the report's headline included
- Ref: tasks.md 2.4; `src/ui/session_pane.rs` `content_metrics`; `src/quick/panel.rs` `wanted_height`
- Planned: the card is headed by its outcome, also in the quick panel.
- Implemented: panel sizing unchanged. With the 85-entry report collapsed the panel is 324 px and the headline is above the view.
- Why: verified by the review, and it is the panel. The transcript list has 12 px top and `composer_h` (132 px) bottom padding (`body.rs:260`), which GPUI's `max_offset_for_scrollbar` leaves out, so the panel stops 144 px short for any reply. The report's card is only shorter than the others. Counting the padding in a trial gave 468 px with the headline in view.
- Options: (a) accept; (b) accept here and fix `content_metrics` in a separate change, with a panel test; (c) fix it in this change.
- Reviewer recommends: (b), it predates this change and resizes the panel for every conversation.
- Decision: arbiter, (b)
- Status: accepted (closed)

RULING DEV-3: (b) The reviewer's diagnosis matches the code: `content_metrics` (`src/ui/session_pane.rs:383`) uses only `max_offset_for_scrollbar`, while the list adds `TRANSCRIPT_TOP_FADE_H` top padding and `composer_h` bottom padding (`src/ui/session_view/body.rs:260-261`). So the quick panel stops too short for any tall reply, not just this card. Fixing it changes the panel's sizing rule (its design D13) for every conversation, which is outside this change's stated impact. The card itself still draws its headline, so no requirement of this change is broken. The next delegate records the decision in `deviations.md` (Decision: (b), Status: closed) and adds the note below under task 2.4.
AMEND tasks.md DEV-3: Note (DEV-3): in the quick panel the top of a tall reply, this report's headline included, can sit above the view, because `content_metrics` (`src/ui/session_pane.rs`) leaves the transcript list's top and composer padding out of the overflow it reports. Accepted for this change; the fix to `content_metrics` and a quick panel test that a reply taller than the panel keeps its first line in view belong to a separate change.
Decided by: arbiter
Applied: note under 2.4; no code change.

## DEV-4: "N more worktrees" and the note toggle are not reachable by keyboard
- Ref: design.md D4 to D6; tasks.md 2.4 checklist
- Planned: the design checklist asks for keyboard operation; the design has the card use the shared `more_files` and `note` helpers.
- Implemented: the shared helpers unchanged in behaviour; both are clickable `div`s. Section headings are buttons and work by keyboard.
- Why: the helpers also serve other cards, so changing their focus behaviour goes beyond this change.
- Options: (a) accept as shared behaviour and fix it for all cards in a follow-up; (b) make both helpers kit buttons in this change, with a keyboard test.
- Coder and reviewer recommend: (a)
- Decision: arbiter, (a)
- Status: accepted (closed)

RULING DEV-4: (a) The premise holds: `more_files` (`tool_cards.rs:2345`) and `note_line` (`tool_cards.rs:1860`) are clickable `div`s, and the acceptance card and the `warnings` / follow-up notes use them too (`tool_cards.rs:1840, 2207, 2338`). Design D4 asks for keyboard use only for section headings, which are kit buttons and covered by `section_heading_by_keyboard`. D6 says this card uses the shared helpers. So accepting matches the design, while making the helpers buttons would change other cards' behaviour beyond this change. The next delegate records the decision in `deviations.md` (Decision: (a), Status: closed) and adds the note below under task 2.4.
AMEND tasks.md DEV-4: Note (DEV-4): "N more worktrees" and the note toggle cannot be reached by keyboard, because the shared helpers `more_files` and `note_line` in `tool_cards.rs` are clickable `div`s for every card that uses them. Accepted as shared behaviour; making them kit buttons with a keyboard test, for all cards, belongs to a follow-up change. Section headings work by keyboard (`section_heading_by_keyboard`).
Decided by: arbiter
Applied: note under 2.4; no code change.

## DEV-5: D6 named a helper the card does not use
- Ref: design.md D6
- Planned: the card uses the private helpers `mono_text`, `note` and `outcome_icon` of `tool_cards.rs`.
- Implemented: it uses `mono_text`, the neutral variant of `note` (DEV-2) and `more_files`; no `outcome_icon`.
- Why: the headline has no outcome icon, and D5 asks for an icon only on the attention reasons. The list in D6 was corrected; the decision (a child module, helpers not made wider) is unchanged.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer
