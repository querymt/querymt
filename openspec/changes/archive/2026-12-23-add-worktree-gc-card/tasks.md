# Tasks

## Verification commands

Run these from the repository root. Paths starting with `src/` and `knowledge/` are relative to `crates/querymt-gpui`.

- **Check:** `cargo check -p querymt-gpui`
- **Focused tests:** `cargo t-gpui -E 'test(/<name>/)'`
- **Format:** `cargo fmt -p querymt-gpui -- --check`
- **Clippy:** `cargo cl-gpui`

Scenario references have the form `<capability> / <Scenario name>`. Session tests are plain `#[test]` in `src/session/worktree_reply.rs`. Window tests are `#[gpui_kit::test]` through the production `SessionPane`, next to `two_workspaces_table` in `src/ui/session_view/tools/tests.rs`.

## 1. Decode the reply

- [x] 1.1 Add `WorktreeReply::Gc(Box<GcReply>)`, its types and the `gc` arm of `WorktreeReply::decode` in `src/session/worktree_reply.rs`: sections grouped and ordered as in design D1, reasons as text and unknown actions as JSON as in D2. Keep the build green with an arm in `reply_card` that draws the sections' titles and counts until group 2. Replace `gc_reply_lists_workspaces`, which pins the JSON fallback. Verify with `cargo t-gpui -E 'test(/worktree_reply/)'` and these tests on the sections:
  - `desktop-worktree-replies / Collected worktrees by outcome`: `collected_worktrees_by_outcome`, for the arguments `gc` and `gc --dry-run`
  - `desktop-worktree-replies / Kept worktrees by reason`: `kept_worktrees_by_reason`
  - `desktop-worktree-replies / Unknown reason for keeping`: `unknown_reason_for_keeping`, plus a kept entry without a reason
  - `desktop-worktree-replies / Unknown collection action`: `unknown_collection_action`, plus replies without `entries` and with an entry without `workspace_id`
- [x] 1.2 Add the wording as pure functions beside the types: the headline for a collection and for a dry run (outcomes with none left out, first word capitalised), the section titles, and the "now archived" / "would be archived" text of an entry. Verify with:
  - `desktop-worktree-replies / Collected worktrees by outcome`: `collection_headline`
  - `desktop-worktree-replies / Dry run report`: `dry_run_report` (headline, archived wording, note)
  - `desktop-worktree-replies / Kept but archived`: `kept_but_archived`

## 2. Draw the card

- [x] 2.1 Add `src/ui/session_view/tool_cards/worktree_gc.rs` (design D4 to D6) and replace the arm from 1.1 with it: headline with the `dry run` chip, sections with a heading button, rows per outcome, the note, and `Nothing to collect`. Verify that the window tests find or miss the expected debug selectors:
  - `desktop-worktree-replies / Nothing to collect`: `nothing_to_collect`
  - `desktop-worktree-replies / Dry run report`: `dry_run_report_is_marked` (chip and note present; chip absent for a collection)
  - `desktop-worktree-replies / Kept worktrees by reason`: `kept_reasons_needing_attention_are_marked`
  - `desktop-worktree-replies / Unknown collection action`: `unknown_collection_action_shows_json`

  Note (DEV-2): the reply's note uses a neutral variant of `note` in `tool_cards.rs`, `IconName::Info` in `p.dim`, with the same one-line toggle, copy button and `card-note` selector. The other callers (`warnings`, `follow_up_note`) keep the `TriangleAlert` in `p.warn`. Verify with `cargo t-gpui -E 'test(/dry_run_report_is_marked|card_note|follow_up/)'` and the full `cargo t-gpui` (source budget).
- [x] 2.2 Add the open and closed state of a section and its row limit (design D4), with `more_files` in `tool_cards.rs` taking the noun as a parameter. Verify by clicking in the window, and that the acceptance card's tests still pass:
  - `desktop-worktree-replies / Small report starts open`: `small_report_starts_open`, plus 9 entries, which start collapsed
  - `desktop-worktree-replies / Opening one section of a large report`: `opening_one_section_of_a_large_report`
  - `desktop-worktree-replies / Showing the rest of a section`: `showing_the_rest_of_a_section`
- [x] 2.3 Check that the existing requirements "Copy keeps the reply text" and "Replayed replies use the same card" hold for the new card: `copy_a_collection_report` (the clipboard holds the whole reply, indented, with sections collapsed) and `collection_report_after_reload` in `src/session/projection.rs`, next to the test of `desktop-worktree-replies / Publish after reload`.
- [x] 2.4 Look at the card offscreen instead of with the driver (`cargo d-gpui` cannot show a mocked reply without running the command, see DEV-1). In a temporary ignored test, capture the real `QmtApp` with `HeadlessAppContext::capture_screenshot` and a mocked reply of 85 entries in the proportions of the recorded dry run (10 removed, 40 reconciled, 3 with expired refs that carry `pruned_refs`, 26 `not_integrated`, 6 `unpreserved_content`). Do not run a real collection. Take screenshots in a light and a dark theme, in a narrow window and in the quick panel; for the panel, put the session into the panel's pane through `adopt_for_test`, as `show_view` in `src/quick/tests.rs` does. Check the screenshots item by item against the review checklist of the `gpui-kit-design-guides` skill. `section_heading_by_keyboard` covers the keyboard toggle of a heading. Record the findings under this task. If the quick panel cannot be captured this way, say so here and say what was tried.

  **Findings (coder run 1; task left unticked, see DEV-1 in `deviations.md`).** Not done as written: `cargo d-gpui` cannot show a mocked reply (the reply comes from a live agent, and a real `/worktree gc --dry-run` is excluded), so I used the offscreen film harness (`HeadlessAppContext::capture_screenshot`, the real `QmtApp` with a fixture session, a mocked `agent_message_chunk` with `slashCommand` meta) in a temporary ignored test, since removed. Screenshots (not committed) in `/tmp/gc-card/`: 85 entries in the recorded proportions (10/40/3/26/6) and a 5-entry report with `check_failed`, `refused`, a kept-and-archived entry and expired refs; dark and light; 1100 and 640 px wide; collapsed and with a section opened.
  - Works: the headline reads `Would remove 10 · reconcile 40 · expire refs of 3 · keep 32` with the `dry run` chip; five collapsed headings; the note is one line with its chevron; opened sections list the full IDs with `ready` and `2 refs kept` on the right; both themes read well, the warning headings are orange with the triangle in both.
  - Found and fixed: at narrow widths the `ready` / `now archived` facts took the width of the ID (the ID vanished) and headings ran past the card. Rows now wrap the facts below the ID and headings truncate. At 640 px the card is clean. At 420 px with the sidebar open the whole pane overflows (the composer is cut too), so the card truncates (`01a2a2ca…`, `Kep…`) and its detail text wraps word by word; that is the pane, not the card, and was not changed.
  - Not done: the quick panel (the panel has no session until a prompt is sent, and the film harness cannot script a slash-command reply, so no mocked report could be put into it; it draws the same `SessionPane` card); the keyboard toggle of a heading (the heading is a `kit::button`, which is focusable, but I did not press keys on it); the review checklist of `gpui-kit-design-guides` was not walked through.
  - Review: the keyboard toggle now has a window test, `section_heading_by_keyboard` (Tab, Enter, Space); the heading had no accessible name and now has one, with its expanded state. The mocked `not_integrated` detail in the screenshots ("the worktree the latest result ...") is not text the agent writes. The mocked entries with expired refs carry no `pruned_refs`, so the small-report screenshots do not show ref names. The dry-run note shows a warning triangle, see DEV-2.

  **Findings (coder run 2, done as amended).** Temporary ignored film test, since removed. Screenshots (not committed) in `/tmp/gc-card/run2/`: `main900-*` and `main640-*` (the real `QmtApp`; 900 px is the native minimum), `panel-*` (quick panel through `adopt_for_test`), `zoom20-*` (20 px base font); dark and light; an 85-entry report (10/40/3/26/6, `pruned_refs`, details worded as in `gc.rs`) and an 8-entry one. Fixed: rows now indent under their heading's title, row facts share the ID's baseline, pruned ref names wrap, and the note is neutral (DEV-2). Seen and not changed: at 640 px the composer's send button overflows the composer (the pane, not the card); in the quick panel a large report's headline can start above the view (DEV-3).

  Checklist of `gpui-kit-design-guides`, judged from the screenshots:
  1. Task clear: pass (headline, `dry run` chip, counted headings); quick panel exception in DEV-3.
  2. Actions keep their promise: pass.
  3. Hierarchy restrained: pass (warning colour only on attention reasons).
  4. Could do less: pass (large reports start collapsed; the lifecycle word repeats on rows, as planned).
  5. Structure exact: pass after the fixes; the shared note's icon sits a few px left of the heading chevrons.
  6. Component system: partial; headings are kit buttons and colours come from the palette, but "N more worktrees" and the note toggle are clickable `div`s (DEV-4).
  7. States and constraints: themes, widths and large font pass; headings work by keyboard (`section_heading_by_keyboard`), "more" and the note do not (DEV-4). The empty state is covered by `nothing_to_collect`, not screenshotted. No motion; English only.
  8. Real window: offscreen only, with mocked data (DEV-1).

  **Review of run 2.** The cause of DEV-3 is the panel's sizing, not the card: a temporary test (since removed) gave the same heights (324 px for the 85-entry report, 484 px for a ten-row `/worktree list`), both with 144 px of list padding missing from the measured overflow. The report's panel is lower only because its collapsed card is shorter. See DEV-3.

  Note (DEV-3): in the quick panel the top of a tall reply, this report's headline included, can sit above the view, because `content_metrics` (`src/ui/session_pane.rs`) leaves the transcript list's top and composer padding out of the overflow it reports. Accepted for this change; the fix to `content_metrics` and a quick panel test that a reply taller than the panel keeps its first line in view belong to a separate change.

  Note (DEV-4): "N more worktrees" and the note toggle cannot be reached by keyboard, because the shared helpers `more_files` and `note_line` in `tool_cards.rs` are clickable `div`s for every card that uses them. Accepted as shared behaviour; making them kit buttons with a keyboard test, for all cards, belongs to a follow-up change. Section headings work by keyboard (`section_heading_by_keyboard`).

## 3. Fixture and documentation

- [x] 3.1 Add `gc` with the agent's description (`crates/agent-core/src/slash/builtin.rs`) to `WORKTREE_SUBS` in `src/ui/keys/tests.rs`, now eleven subcommands. Verify with `cargo t-gpui -E 'test(/subcommand/)'`.
- [x] 3.2 Describe the card in `knowledge/ui.md` ("Command rows" and the module table) and the decoded reply in `knowledge/sessions.md`, and list `add-worktree-gc-card` in `knowledge/README.md` with the other changes that number their own decisions. Add an entry under "Unreleased" in `CHANGELOG.md`. Verify with `cargo run -p querymt-agent --example repository_knowledge -- --root . check`, after acknowledging the records of the notes that changed.

## 4. Integration

- [x] 4.1 Run `cargo check -p querymt-gpui`, the full `cargo t-gpui` (it includes the source budget test), `cargo fmt -p querymt-gpui -- --check` and `cargo cl-gpui`. Record the results here. No package depends on `querymt-gpui`, so there are no downstream packages to test.
  **Results (tree `5d62e92b697fe354ab593813f0a38167f9dcf9b0`):** `cargo check -p querymt-gpui` ok; `cargo t-gpui`: 1919 passed, 10 skipped (source budget test included); `cargo fmt -p querymt-gpui -- --check` ok; `cargo cl-gpui` clean; `repository_knowledge -- --root . check`: no `querymt-gpui` warnings left (the remaining ones are `crates/agent/knowledge/profiles.md`, not touched by this change). 4.2: the wasm32 build finished; its one warning (`round_ends` unused, `segment_bar.rs`) is not from this change. 4.3: `Change 'add-worktree-gc-card' is valid`.
  **After the review's fixes (tree `2169a02fe56cb04c1036c812499984e9b6b64df3`):** the same checks again, all ok; `cargo t-gpui`: 1920 passed, 10 skipped.
  **After DEV-1 and DEV-2 (tree `1fdd8b30056406b27a8ee6daacbe5cdc6324a620`):** `cargo check -p querymt-gpui` ok; `cargo t-gpui`: 1920 passed, 10 skipped; `cargo fmt -p querymt-gpui -- --check` ok; `cargo cl-gpui` clean; wasm32 build ok (the same `round_ends` warning); `openspec validate` valid; `repository_knowledge` check: only `crates/agent/knowledge/profiles.md` warnings left.
  **After the whole-change review (tree `9789193ec5ba33aa9175924fe90a333b49575e14`):** two fixes in `worktree_gc.rs`: a removed or missing checkout that kept no refs now says "0 refs kept", and expired ref names follow the code size setting. The same checks again, with the same results; `cargo t-gpui`: 1920 passed, 10 skipped. No new screenshots were taken.
- [x] 4.2 Build for the web: `RUSTC_BOOTSTRAP=1 cargo build --locked -p querymt-gpui --bin querymt-gpui --target wasm32-unknown-unknown`.
- [x] 4.3 Run `openspec validate add-worktree-gc-card --strict`.
