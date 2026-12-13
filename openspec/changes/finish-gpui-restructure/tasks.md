# Tasks

This change has no spec delta (`skip_specs: true`). Every task preserves behaviour, and the
existing `querymt-gpui` tests are the regression suite. **The gate** (the same as in
`restructure-gpui-large-modules`) runs in this order:

1. `cargo check -p querymt-gpui`
2. `cargo check -p querymt-gpui --target wasm32-unknown-unknown`
3. focused `cargo nextest run -p querymt-gpui --bins -E 'test(/<filter>/)'`
4. `cargo t-gpui --no-fail-fast`
5. `cargo fmt -p querymt-gpui -- --check`
6. `cargo cl-gpui`

The tool's tests run with
`cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml`.

**Film check:** render a scene with
`QMT_FILM_SCENE=crates/querymt-gpui/film/scenes/<scene>.toml QMT_FILM_OUT=target/film-<step> cargo nextest run -p querymt-gpui --bins --run-ignored only -E 'test(=film::film_scene)'`
and compare the md5 of its stills with a baseline rendered before the step.

Move plans and group files go under `openspec/changes/finish-gpui-restructure/plans/`.

## 1. Honest reasons (lands first)

- [x] 1.1 Rewrite the `reason` of the 13 `#[expect(clippy::too_many_lines)]` attributes in `src/ui/{agents,start,sidebar,settings,sessions,mod,mesh_join,log_view,inbox,delegates}.rs` and `src/session/golden.rs` from `"split pending: restructure-gpui-large-modules"` to `"split pending: finish-gpui-restructure"` (design D1). Verify that `rg -n 'split pending: restructure-gpui-large-modules' crates/querymt-gpui/src` finds nothing, that `rg -c 'split pending: finish-gpui-restructure' crates/querymt-gpui/src` totals 13, and that `cargo cl-gpui` is clean.
- [x] 1.2 Update `crates/querymt-gpui/knowledge/development.md` ("The lint": the reason string, and that `finish-gpui-restructure` removes the remaining expectations). Change the "Follow-up changes" bullet of `openspec/changes/restructure-gpui-large-modules/tasks.md` to name `finish-gpui-restructure`. Verify that `cargo run -p querymt-agent --example repository_knowledge -- --root . check` exits 0 (after `acknowledge --whole-document --apply` of the notes whose sources changed).
  - Run: `rg` shows 0 old reasons and 13 new; `cargo cl-gpui` clean; repository knowledge `check` exits 0 after `acknowledge --whole-document --apply` of `development.md` and `ui.md`.

## 2. Close out `restructure-gpui-large-modules`

- [ ] 2.1 Once the `restructure-gpui-large-modules` branch has merged into `main` as a merge commit, add its pure-move commits to `.git-blame-ignore-revs`, one hash per line, each with a comment naming its task (design D8). The candidates come from that change's `tasks.md`: the "pure move" commits of 4.2 to 4.10 (`33cff9959`, `87f7dad82`, `e9a620da0`, `50b828acf`, `f241bcb11`, `e8c75b8b4`, `5d42ae8d2`, `aebbe0ea1`, `145c0711a`), the test-file moves (`a95f7a561`, `a5ecd4e6d`, `3b561735c`, `cb5498a36`, `7848c12a8`, `e4bf5fded`) and the file splits (`82b047bd5`, `185c5c8ad`, `1a14c5467`, `4b30959d2`, `08de04a47`, `d855cd2c8`, `83d9857a5`). Include only commits that `git show --stat` confirms are moves, and leave out structural commits (5.x, the extractions). Verify that `git merge-base --is-ancestor <hash> main` succeeds for every listed hash and that `git blame --ignore-revs-file .git-blame-ignore-revs crates/querymt-gpui/src/store.rs` runs.
- [ ] 2.2 Archive `restructure-gpui-large-modules` (`openspec-archive-change`, after 1.1 and 2.1). Then repoint every citation of `openspec/changes/restructure-gpui-large-modules/` in `crates/querymt-gpui/knowledge/*.md`, `crates/querymt-gpui/src` module docs and `.qmt/knowledge.toml` to the archive directory. Verify that `rg -n 'changes/restructure-gpui-large-modules' crates/querymt-gpui .qmt` finds nothing, that `openspec list` no longer shows the change, and that the repository knowledge check exits 0.

## 3. `regroup`: field attributes and renames

- [x] 3.1 Make `gpui-restructure regroup` move a field's outer attributes and doc comments (`#[cfg(..)]`, `///`) with it into the group struct. Use the `ra_ap_syntax` `RecordField` range, and keep the attribute on that field in the owner's struct literals (design D6). Verify with the unit test `a_cfg_field_keeps_its_attribute_in_the_group` and the tool's test suite.
  - Run: `cargo nextest run --manifest-path crates/querymt-gpui/tools/restructure/Cargo.toml` -> 47 passed. `RecordField`'s node range already holds docs and attributes, so the group struct carried `#[cfg]` and `///` from the start; the new test `a_cfg_field_keeps_its_attribute_in_the_group` pins it. The tool does not rewrite struct literals at all (they are listed for the compiler), so the cfg attribute on a literal's field is kept by hand; this is documented in `knowledge/development.md`.
- [x] 3.2 Add a per-group `rename = { old = "new" }` table to the groups TOML, applied to the struct definition and to every prefixed access (design D6). Verify with the unit test `a_renamed_member_is_rewritten_at_every_access` and the tool's test suite.
  - Run: same suite, `a_renamed_member_is_rewritten_at_every_access` passes (struct definition and prefixed accesses, host and wasm index occurrences de-duplicated). `reference_edits` now returns replacements (length, text), `apply` was dropped in favour of `apply_replacements`.
- [x] 3.3 Document `regroup` (groups TOML with `rename`, attribute handling, and fixing struct literals from compiler errors) in the "Restructuring large modules" section of `knowledge/development.md`. Verify that the documented command runs as written on a fixture and that the repository knowledge check exits 0.
  - Run: the documented command ran as written (`regroup --groups ...` with a `rename` table, `AgentsUi` fields of `QmtApp`, fresh host and wasm indexes): 44 accesses prefixed in 4 files, 6 struct-literal occurrences left for the compiler; `cargo check` then failed only on those literals and on the `Default` derive (documented), and the trial was reverted. Repository knowledge check exits 0.

## 4. Long functions on existing page structs and the golden fixtures

Each task is one commit: split by region (design D2), remove the `#[expect]` where there is one, and run the gate with the named filter.

- [x] 4.1 Split `gpui_fixtures::all()` (`src/session/golden.rs`) into `history()`, `commands()`, `compaction()`, `snapshot()`, `undo()` and `input()`, chained in the current order. Shared closures become private functions. Remove its `#[expect]`. Verify that the gate passes with filter `test(/golden_fixtures/)` (every scenario still matches its file under `tests/golden/session/`, run without `UPDATE_GOLDEN`), that `git status crates/querymt-gpui/tests/golden` is clean, and that the scenario names and their order are unchanged (the names `gpui_fixtures::all()` returns, compared before and after with a temporary assertion that is not committed).
  - Run: split into eight contiguous groups instead of six prefix groups, because the table is not grouped by prefix (`history:` is split by `commands:`, `snapshot:` by `undo:`). Groups: `history`, `commands`, `history_paging`, `compaction`, `snapshot_transcripts`, `undo`, `snapshot_steering`, `input_cases` (`snapshot` and `input` are existing helper names). Chaining by prefix would have reordered five scenarios, so the contiguous split keeps the order. The 19 names and their order were dumped before and after with a temporary test (not committed): `cmp` identical. Gate: both checks, `test(/golden_fixtures/)` 1 passed, `cargo t-gpui --no-fail-fast` 1744 passed / 9 skipped, fmt, `cargo cl-gpui` clean; `git status crates/querymt-gpui/tests/golden` clean.
- [x] 4.2 Split `QmtApp::render_log_view` (`src/ui/log_view.rs`) and remove its `#[expect]`. Verify the gate with filter `test(/log_view/)`.
  - Run: split `render_log_view` into `log_header`, `log_toolbar` and `log_body`; `#[expect]` removed. Gate: both checks, `test(/log_view/)` 4 passed, `cargo t-gpui --no-fail-fast` 1744 passed (1 leaky) / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 4.3 Split `QmtApp::delegate_list` (`src/ui/delegates.rs`) and remove its `#[expect]`. Verify the gate with filter `test(/delegates/)`.
  - Run: split `delegate_list` into `delegate_conflict`, `delegate_error`, `delegate_unavailable`, `delegate_persistence`, `delegate_rows`, `delegate_row` and `delegate_orphans` (shared inputs in a private `RouteCtx`); `#[expect]` removed. Gate: both checks, `test(/delegates/)` 7 passed, `cargo t-gpui --no-fail-fast` 1744 passed / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 4.4 Split `QmtApp::render_side_menu` (`src/ui/sidebar.rs`) and remove its `#[expect]`. Verify the gate with filter `test(/sidebar/)`.
  - Run: split `render_side_menu` into free item builders (`side_pin_item`, `side_lifecycle_items`, `side_fork_item`, `side_fork_error`, `side_move_item`, `side_delete_item`) and `side_copy_path_item` / `side_copy_id_item`; element IDs unchanged; `#[expect]` removed. Gate: both checks, `test(/sidebar/)` 24 passed, `cargo t-gpui --no-fail-fast` 1744 passed / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 4.5 Split `RequestCards::request_card` (`src/ui/inbox.rs`) and remove its `#[expect]`. Verify the gate with filter `test(/inbox|request_card/)`, and that the film check of `smoke.toml` matches its baseline.
  - Run: split `request_card` into `card_view` (resolved state, `CardView`), `card_header`, `card_context` and `card_body`; `#[expect]` removed. Gate: both checks, `test(/inbox|request_card/)` 2 passed, `cargo t-gpui --no-fail-fast` 1744 passed / 9 skipped, fmt, `cargo cl-gpui` clean. Film check of `smoke.toml` (baseline rendered before the step at the previous commit into `crates/querymt-gpui/target/film-base-smoke`, the test writes below the crate): md5 of all 4 stills identical.

## 5. `QmtApp` sub-states, each followed by its page's long functions

Each regroup is one structural commit. Write the group in `plans/qmt-app-groups.toml` (owner `ui/QmtApp#`, file `src/ui/mod.rs`, with the `rename` table of design D4). Run `regroup` against fresh host and wasm indexes of current `main`, then fix the struct literals and patterns the compiler lists, including `src/film/mod.rs` and the test rigs. Move the group's struct and its pure methods into the module named in design D4, then run the gate.

- [x] 5.1 Regroup `SessionsUi` (`self.sessions`). Move `confirm_session_delete` handling and the group-limit and child-toggle bookkeeping onto it, with the plain tests `sessions_ui_toggles_children_per_session_key` and `sessions_ui_reports_a_pending_delete_as_an_overlay`. Verify the gate with filter `test(/sessions|sessions_ui/)`.
  - Run: `regroup` with `plans/sessions-ui.toml` (7 fields, renamed `query`, `filters`, `groups`, `list`, `shown`, `children`, `confirm_delete`) against fresh host and wasm indexes of `df7c4dd6e`: 36 accesses prefixed in 5 files, 7 struct-literal occurrences fixed by the compiler. `SessionsUi` lives in `src/ui/sessions/state.rs` (`sessions.rs` would have gone over the 2,000-line budget), with `new(window, cx: &mut App)`, `group_limit`, `set_group_limit`, `toggle_children`, `has_overlay`, `close_overlays`; `QmtApp::new` builds it. The two tests need a window for the query input, so they are `#[gpui_kit::test]`s with `TestAppContext`, not plain `#[test]`s (the group holds an `Entity<InputState>`; design D3 allows this). Gate: both checks, `test(/sessions|sessions_ui/)` 31 passed, `cargo t-gpui --no-fail-fast` 1746 passed / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 5.2 Split `QmtApp::render_sessions` (`src/ui/sessions.rs`) by region, taking `&SessionsUi` where a region needs only the page state. Remove its `#[expect]`. Verify the gate with filter `test(/sessions/)`.
  - Run: split `render_sessions` into `sessions_data` (+ `SessionsData`), `sessions_entries`, `sessions_header`, `sessions_search`, `sessions_tabs`, `sessions_refinements`, `sessions_coverage`, `sessions_inline_error`, `sessions_body` and free `sessions_global_key` / `retry_button`, in the new child module `src/ui/sessions/regions.rs` (keeps `sessions.rs` under the file budget). `#[expect]` removed. No region needs only `&SessionsUi`: they read the store snapshot (`SessionsData`), and `sessions_search` / `sessions_body` take the app. Gate: both checks, `test(/sessions/)` 31 passed, `cargo t-gpui --no-fail-fast` 1746 passed / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 5.3 Regroup `SettingsUi` (`self.settings`, including the native-only `quick_recording` and `quick_focus`, which keep their `#[cfg]`), with `has_overlay()` and `close_overlays()` and the plain test `settings_reports_an_open_method_menu_only_on_its_page`. Update the route mapping in `src/ui/nav.rs` (`Route::Settings`). Verify the gate with filter `test(/settings|nav::/)`, and that the wasm check passes with the cfg-gated fields inside the group.
  - Run: `regroup` with `plans/settings-ui.toml` (19 fields, `settings_tab` renamed `tab`, the native-only `quick_recording` / `quick_focus` keep their `#[cfg]` inside the group) against fresh host and wasm indexes of `4919ef854`: 106 accesses prefixed in 12 files, 19 struct-literal occurrences fixed by hand. `SettingsUi` lives in `src/ui/settings/state.rs` (`settings.rs` is a budget-exception file) with `new(window, cx: &mut App)` (creates the key and OAuth inputs and the focus handle), `has_overlay(on_settings_page)`, `close_menus()` and `close_confirmation()`. Deviation: no single `close_overlays()`, because Escape closes the theme select early and the reset confirmation late in `close_topmost`, and one method would change that order. `nav.rs` `overlay_open` uses `has_overlay`; the route mapping needed no change beyond the regroup's prefixing. The test `settings_reports_an_open_method_menu_only_on_its_page` is a `#[gpui_kit::test]` (the group holds input handles). `QmtApp::new` fell under 250 code lines through this regroup, so its now-unfulfilled `#[expect]` was removed here (clippy demanded it). Gate: both checks (wasm with the cfg-gated fields inside the group), `test(/settings|nav::/)` 51 passed, `cargo t-gpui --no-fail-fast` 1747 passed / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 5.4 Split `QmtApp::settings_providers` (`src/ui/settings.rs`, about 620 code lines) by region (provider list, provider row, auth-method menu, key editor, OAuth, maintenance and failed plugins). Remove its `#[expect]`. Verify the gate with filter `test(/settings/)`, and lower the `src/ui/settings.rs` ceiling if the ratchet asks for it.
  - Run: split `settings_providers` (746 lines) into `provider_view` (+ `ProvView`, copied from the runtime once), `provider_overview`, `provider_rows`, `provider_card`, `provider_primary`, `provider_oauth_box`, `provider_details`, `provider_method_select`, `provider_actions`, `provider_key_editor`, `provider_maintenance` and `provider_error`, in the new child module `src/ui/settings/providers.rs` (`provider_row` was taken by the mesh page, hence `provider_card`). `#[expect]` removed. `settings.rs` is now 1,728 production lines, so the source-budget ratchet asked to drop its exception entry (ceiling 2,937): done. Gate: both checks, `test(/settings/)` 30 passed, `cargo t-gpui --no-fail-fast` 1747 passed / 9 skipped, fmt, `cargo cl-gpui` clean.
- [x] 5.5 Regroup `AgentsUi` (`self.agents`), with `has_overlay()` and the plain test `agents_ui_reports_the_dialog_and_delete_confirmation`. Verify the gate with filter `test(/agents|nav::/)`.
  - Run: AgentsUi in src/ui/agents/state.rs (plan plans/agents-ui.toml; AgentDialog moved with it, d_* renamed name/command/address); gate /agents|nav::/ 37 passed, host+wasm check, fmt, cargo cl-gpui clean
- [x] 5.6 Split `QmtApp::agent_row`, `QmtApp::render_overlay` and `QmtApp::render_details` (`src/ui/agents.rs`), one commit each, removing their three `#[expect]`s. Verify the gate with filter `test(/agents/)` after each.
  - Run: agent_row -> agents/row.rs (8500f7312), render_overlay -> six per-modal fns (c92d00376), render_details -> agents/details.rs; three expects removed; gate /agents/ 16 passed (/agents|mesh/ 158 passed after overlay), host+wasm check, fmt, cargo cl-gpui clean
- [x] 5.7 Regroup `MeshUi` (`self.mesh`, including `sharing` and the native-only `confirm_mesh`), with `has_overlay()` and the plain test `mesh_ui_reports_invite_join_and_pending_actions`. Verify the gate with filter `test(/mesh/)` and the wasm check.
  - Run: MeshUi in src/ui/mesh/state.rs (plan plans/mesh-ui.toml; mesh_details/confirm_mesh/mesh_action renamed details/confirm/action; confirm_open/close_confirm moved off QmtApp; SharingPage::new takes &mut App); gate /mesh|nav::|backspace|keys::/ 253 passed, wasm check, fmt, cargo cl-gpui clean
- [x] 5.8 Split `QmtApp::render_join_dialog` (`src/ui/mesh_join.rs`) and remove its `#[expect]`. Verify the gate with filter `test(/mesh_join|join/)`.
  - Run: render_join_dialog split into mesh_join/cards.rs (JoinView read once, confirm_restart_card, progress_card, editing_card and helpers); expect removed; gate /mesh_join|join/ 50 passed, host+wasm check clean, fmt, cargo cl-gpui clean
- [x] 5.9 Regroup `PaletteUi` (`self.palette_ui`). Verify the gate with filter `test(/keys::|palette/)`.
  - Run: PaletteUi (field palette_ui; palette->state, palette_open->open, _mode->mode, _highlight->highlight, _rows->rows) in keys/palette.rs, plan plans/palette-ui.toml, has_overlay used by overlay_open, test palette_ui_reports_an_open_palette_as_an_overlay; gate /keys::|palette/ 99 passed, wasm check, fmt, cargo cl-gpui clean
- [x] 5.10 Regroup `StartUi` (`self.start`) with the nested `OptionSelect` (`self.start.select`), with the plain test `option_select_moves_the_cursor_within_the_filtered_rows` for the profile cursor logic of `src/ui/profile_select.rs`. Verify the gate with filter `test(/start|profile_select|model_picker/)` and that the film check of `smoke.toml` matches its baseline.
  - Run: OptionSelect (profile_select.rs, nested as start.select; plans option-select.toml then start-ui.toml) and StartUi (start/state.rs); test option_select_moves_the_cursor_within_the_filtered_rows; gate /start|profile_select|model_picker/ 185 passed, wasm check, fmt, cargo cl-gpui clean; film smoke (4 stills) and smoke-panel (5) identical to base re-rendered at the pre-regroup commit
- [ ] 5.11 Split `QmtApp::render_start` (`src/ui/start.rs`) by region (workspace, composer, options panel, launch progress) and remove its `#[expect]`. Verify the gate with filter `test(/start/)` and that the film check of `smoke.toml` matches its baseline.
- [ ] 5.12 Rewrite `QmtApp::overlay_open` (`src/ui/nav.rs`) as the shell checks plus each sub-state's `has_overlay()` (design D4). Verify the gate with filter `test(/nav::|backspace/)` (the existing Backspace and overlay tests, `backspace_stays_under_a_sharing_dialog` among them).
- [ ] 5.13 Give each sub-state a constructor (`new(window, cx)` where it creates handles, otherwise `Default`) and reduce `QmtApp::new` (`src/ui/mod.rs`) to composing them and the subscriptions. Remove its `#[expect]`. Verify the gate (full `cargo t-gpui`), that the film checks of `smoke.toml` and `smoke-panel.toml` match their baselines, and that `gpui-restructure report` lists no `QmtApp` field outside the shell and the groups of design D4.
- [ ] 5.14 Update `knowledge/ui.md` and `knowledge/README.md` for the `QmtApp` sub-states (a table of group, module and owned state, and the rule that sub-states never take `Context`). Verify that the repository knowledge check exits 0.

## 6. `SessionPane` sub-states

- [ ] 6.1 Write `plans/session-pane-groups.toml` (owner `ui/session_pane/SessionPane#`; groups `ComposerState` `composer`, `ChromeState` `chrome` and `ItemsState` `items` of design D5) and run `regroup` against fresh host and wasm indexes. Fix struct literals and patterns from compiler errors. Verify the gate with filter `test(/session_view|session_pane|quick::/)` and that the film checks of `smoke.toml` and `smoke-panel.toml` match their baselines.
- [ ] 6.2 Move the pure logic onto the groups (`ComposerState::on_edit` from the `InputEvent::Change` subscription in `SessionPane::with_density`, `ChromeState::close_all`, `ItemsState::retain_for_session`), with the plain tests `an_edit_resets_the_slash_cursor_and_dismissal`, `closing_the_chrome_closes_every_popover` and `edit_card_viewers_are_dropped_when_the_session_changes`. Verify the gate with filter `test(/session_pane|session_view/)`.
- [ ] 6.3 Make private every `SessionPane` field that no module outside `session_pane.rs` reads after 6.1 (from `gpui-restructure report` on a fresh index). Verify the gate and that `report` shows no external read of a now-private field.
- [ ] 6.4 Update `knowledge/sessions.md`, `knowledge/ui.md` and `knowledge/quick-panel.md` for the `SessionPane` groups. Verify that the repository knowledge check exits 0.

## 7. Guard and caller paths

- [ ] 7.1 After the last `#[expect]` is gone, add the check of design D7 to `src/source_budget_tests.rs`: no `too_many_lines` inside an `allow(..)` or `expect(..)` attribute under `src/`, using `blank_literals` so strings and comments do not count. Add the unit tests `a_too_many_lines_expect_is_found` and `too_many_lines_in_a_comment_or_string_is_ignored`. Update "The lint" in `knowledge/development.md` (split the function, do not suppress the lint). Verify that `cargo nextest run -p querymt-gpui --bins -E 'test(/source_budget|too_many_lines/)'` passes, that adding a throwaway `#[expect(clippy::too_many_lines)]` locally makes it fail (then revert), and that the repository knowledge check exits 0.
- [ ] 7.2 Rewrite callers onto module paths for the `crate::store` re-exports with three or fewer reader files outside `src/store*`, and drop those re-exports (design D8). Use `rust-analyzer ssr` with path rules, one commit, and take the reader counts from `gpui-restructure report`. Verify the gate, and that every re-export still in `src/store.rs` has more than three reader files or is used inside `src/store*` only through `pub use`.

## 8. Integration

- [ ] 8.1 On the final tree, verify that `rg -n 'too_many_lines' crates/querymt-gpui/src --type rust` finds only the D7 guard and its tests, and that `cargo cl-gpui` (clippy's count at the unchanged threshold of 250, the only length measure; design D10) is clean on the host target, and on the wasm target with `cargo clippy -p querymt-gpui --all-targets --target wasm32-unknown-unknown -- -D warnings`. Also verify that `QmtApp` holds only the shell fields and groups of design D4, and that `SessionPane` holds only its shell fields and groups of design D5. Record the counts here.
- [ ] 8.2 Run the full gate on the final tree (both checks, `cargo t-gpui --no-fail-fast`, fmt, `cargo cl-gpui`), and run the release web build `bash crates/querymt-gpui/web/build.sh --release` to confirm `crates/querymt-gpui/dist/querymt_gpui_bg.wasm` is produced. `cargo tree -i querymt-gpui` (run in `crates/querymt-gpui`) shows no Cargo dependents. `querymt-agent` embeds the wasm build only through `QMT_UI_DIST`, which the `test-gpui.yml` dashboard-embed job covers.
- [ ] 8.3 Verify that `openspec validate finish-gpui-restructure --strict` passes.

## Progress (stopped after 5.4)

Work was stopped here at the user's request, with the tree on branch `restructure-gpui-large-modules` (one commit per task, gate green at each).

- **Done:** 1.1, 1.2, 3.1, 3.2, 3.3, 4.1 to 4.5, 5.1 to 5.4.
- **Not started:** 5.5 to 5.14, 6.1 to 6.4, 7.1, 7.2, 8.1 to 8.3.
- **Blocked:** 2.1 and 2.2 need `restructure-gpui-large-modules` merged into `main` as a merge commit (it has not merged). 2.2 also needs 2.1.
- **Remaining `#[expect(clippy::too_many_lines)]`:** 5 of the original 13: `QmtApp::agent_row`, `render_overlay` and `render_details` (`ui/agents.rs`), `render_join_dialog` (`ui/mesh_join.rs`) and `render_start` (`ui/start.rs`). `QmtApp::new` lost its expectation in 5.3, because the regroup made it short enough; 5.13 still composes the sub-state constructors.
- **Repository knowledge check does not pass yet.** Tasks 5.1 to 5.4 changed sources that `knowledge/ui.md` and `knowledge/mcp-servers.md` cite, and those notes are acknowledged only after their text is updated (5.14, 6.4). Run `acknowledge --whole-document --apply` for them then, not before. The check last passed at 3.3.
- **Resume notes:**
  - The tool is built at `crates/querymt-gpui/tools/restructure/target/debug/gpui-restructure`. A regroup needs fresh host and wasm indexes of the current tree: run `index` and `index --target wasm32-unknown-unknown` in parallel (about 5 minutes).
  - The plans so far are `plans/sessions-ui.toml` and `plans/settings-ui.toml`. The next group is `AgentsUi` (5.5).
  - New sub-state code goes into a child module (`sessions/state.rs`, `settings/state.rs`) where the page file is near the 2,000-line budget or in its exceptions table.
  - A group that holds an `Entity<InputState>` or a `FocusHandle` cannot derive `Default`: remove the derive the tool writes and add `new(window, cx: &mut App)`. Tests of such groups are `#[gpui_kit::test]`, not plain `#[test]`. In a test module do not `use super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
  - The film baselines of `smoke.toml` and `smoke-panel.toml` are in `crates/querymt-gpui/target/film-base-{smoke,panel}`, taken before 4.5. Render again before the next film check, since the tree has moved.
- **Deviations from the task text** (each is also recorded under its task): 4.1 uses eight contiguous groups to keep the order; 5.1 and 5.3 tests need a window, so they are gpui tests; 5.3 has no `close_overlays()` to keep the Escape order; 5.2 and 5.4 put their pieces in child modules.

## Workflow follow-up

- Archive `finish-gpui-restructure` after review.
- Promoting a sub-state to its own GPUI entity or `RenderOnce` component (design D3) is a
  separate, behaviour-bearing proposal if a sub-state turns out to be self-contained.
- Optional ratchet: lower `too-many-lines-threshold` from 250 to 200 in
  `crates/querymt-gpui/clippy.toml`. This adds the 9 functions listed in design D10. It is a
  separate small change.
- The remaining `source_budget` exceptions (`quick/panel.rs`, `ui/automations.rs`,
  `ui/kit.rs`, `ui/session_view/tool_cards.rs`, `ui/settings.rs`) follow the ratchet. Each
  can get its own split change.
