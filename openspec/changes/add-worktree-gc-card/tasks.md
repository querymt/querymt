# Tasks

## Verification commands

Run these from the repository root. Paths starting with `src/` and `knowledge/` are relative to `crates/querymt-gpui`.

- **Check:** `cargo check -p querymt-gpui`
- **Focused tests:** `cargo t-gpui -E 'test(/<name>/)'`
- **Format:** `cargo fmt -p querymt-gpui -- --check`
- **Clippy:** `cargo cl-gpui`

Scenario references have the form `<capability> / <Scenario name>`. Session tests are plain `#[test]` in `src/session/worktree_reply.rs`. Window tests are `#[gpui_kit::test]` through the production `SessionPane`, next to `two_workspaces_table` in `src/ui/session_view/tools/tests.rs`.

## 1. Decode the reply

- [ ] 1.1 Add `WorktreeReply::Gc(Box<GcReply>)`, its types and the `gc` arm of `WorktreeReply::decode` in `src/session/worktree_reply.rs`: sections grouped and ordered as in design D1, reasons as text and unknown actions as JSON as in D2. Keep the build green with an arm in `reply_card` that draws the sections' titles and counts until group 2. Replace `gc_reply_lists_workspaces`, which pins the JSON fallback. Verify with `cargo t-gpui -E 'test(/worktree_reply/)'` and these tests on the sections:
  - `desktop-worktree-replies / Collected worktrees by outcome`: `collected_worktrees_by_outcome`, for the arguments `gc` and `gc --dry-run`
  - `desktop-worktree-replies / Kept worktrees by reason`: `kept_worktrees_by_reason`
  - `desktop-worktree-replies / Unknown reason for keeping`: `unknown_reason_for_keeping`, plus a kept entry without a reason
  - `desktop-worktree-replies / Unknown collection action`: `unknown_collection_action`, plus replies without `entries` and with an entry without `workspace_id`
- [ ] 1.2 Add the wording as pure functions beside the types: the headline for a collection and for a dry run (outcomes with none left out, first word capitalised), the section titles, and the "now archived" / "would be archived" text of an entry. Verify with:
  - `desktop-worktree-replies / Collected worktrees by outcome`: `collection_headline`
  - `desktop-worktree-replies / Dry run report`: `dry_run_report` (headline, archived wording, note)
  - `desktop-worktree-replies / Kept but archived`: `kept_but_archived`

## 2. Draw the card

- [ ] 2.1 Add `src/ui/session_view/tool_cards/worktree_gc.rs` (design D4 to D6) and replace the arm from 1.1 with it: headline with the `dry run` chip, sections with a heading button, rows per outcome, the note, and `Nothing to collect`. Verify that the window tests find or miss the expected debug selectors:
  - `desktop-worktree-replies / Nothing to collect`: `nothing_to_collect`
  - `desktop-worktree-replies / Dry run report`: `dry_run_report_is_marked` (chip and note present; chip absent for a collection)
  - `desktop-worktree-replies / Kept worktrees by reason`: `kept_reasons_needing_attention_are_marked`
  - `desktop-worktree-replies / Unknown collection action`: `unknown_collection_action_shows_json`
- [ ] 2.2 Add the open and closed state of a section and its row limit (design D4), with `more_files` in `tool_cards.rs` taking the noun as a parameter. Verify by clicking in the window, and that the acceptance card's tests still pass:
  - `desktop-worktree-replies / Small report starts open`: `small_report_starts_open`, plus 9 entries, which start collapsed
  - `desktop-worktree-replies / Opening one section of a large report`: `opening_one_section_of_a_large_report`
  - `desktop-worktree-replies / Showing the rest of a section`: `showing_the_rest_of_a_section`
- [ ] 2.3 Check that the existing requirements "Copy keeps the reply text" and "Replayed replies use the same card" hold for the new card: `copy_a_collection_report` (the clipboard holds the whole reply, indented, with sections collapsed) and `collection_report_after_reload` in `src/session/projection.rs`, next to the test of `desktop-worktree-replies / Publish after reload`.
- [ ] 2.4 Look at the card in the running app with the driver (`cargo d-gpui`, "Driving the app" in `knowledge/development.md`) and a mocked reply of 85 entries in the proportions of the recorded dry run (10 removed, 40 reconciled, 3 with expired refs, 26 `not_integrated`, 6 `unpreserved_content`). Do not run a real collection. Take screenshots in a light and a dark theme, in a narrow window and in the quick panel; check them against the review checklist of the `gpui-kit-design-guides` skill and that a heading toggles with the keyboard. Record the findings under this task. If the quick panel cannot be driven, say so here.

## 3. Fixture and documentation

- [ ] 3.1 Add `gc` with the agent's description (`crates/agent-core/src/slash/builtin.rs`) to `WORKTREE_SUBS` in `src/ui/keys/tests.rs`, now eleven subcommands. Verify with `cargo t-gpui -E 'test(/subcommand/)'`.
- [ ] 3.2 Describe the card in `knowledge/ui.md` ("Command rows" and the module table) and the decoded reply in `knowledge/sessions.md`, and list `add-worktree-gc-card` in `knowledge/README.md` with the other changes that number their own decisions. Add an entry under "Unreleased" in `CHANGELOG.md`. Verify with `cargo run -p querymt-agent --example repository_knowledge -- --root . check`, after acknowledging the records of the notes that changed.

## 4. Integration

- [ ] 4.1 Run `cargo check -p querymt-gpui`, the full `cargo t-gpui` (it includes the source budget test), `cargo fmt -p querymt-gpui -- --check` and `cargo cl-gpui`. Record the results here. No package depends on `querymt-gpui`, so there are no downstream packages to test.
- [ ] 4.2 Build for the web: `RUSTC_BOOTSTRAP=1 cargo build --locked -p querymt-gpui --bin querymt-gpui --target wasm32-unknown-unknown`.
- [ ] 4.3 Run `openspec validate add-worktree-gc-card --strict`.
