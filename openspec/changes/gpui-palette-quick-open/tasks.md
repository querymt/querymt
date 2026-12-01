# Tasks

All paths are relative to `crates/querymt-gpui`. Tests run with `cargo t-gpui -E 'test(/<name>/)'` and lint with `cargo cl-gpui`. Scenario tests are named after the scenario in snake_case and drive the palette through simulated keystrokes on the existing `TestAppContext` rig in `src/ui/keys.rs`.

## 1. Scopes and shortcuts

- [x] 1.1 Add `Scope` and `scope_of(query) -> (Scope, &str)` in `src/ui/keys.rs` and rename `PaletteMode::Commands` to `PaletteMode::Search` (design D1). Verify: unit test `scope_of_cases` over a table: empty, `foo`, `>`, `>foo`, ` > foo`, `/`, `/foo`, `> /foo`, `>/`, `a>b`, `a/b`.
- [x] 1.2 Add the `ToggleSessionSwitcher` action on `cmd-p` / `ctrl-p`, move `ToggleCommandPalette` to `cmd-shift-p` / `ctrl-shift-p`, and give `QmtApp::toggle_palette` the scope and the four cases of design D2. Covers `command-palette` / Open the session scope, Open the command scope, Same shortcut closes the palette, Other shortcut switches the scope, Shortcut closes the theme list. Verify: tests `open_the_session_scope`, `open_the_command_scope`, `same_shortcut_closes_the_palette` (the composer has focus afterwards), `other_shortcut_switches_the_scope`, `shortcut_closes_the_theme_list` (the earlier theme is applied again).
- [x] 1.3 Check that `CommandState::set_query(">")` leaves the cursor after the `>` and nothing selected; if not, place the cursor in the same update (design D2). Verify: in `open_the_command_scope`, typing `side` after opening gives the search `>side`.
- [x] 1.4 Point the test helper `open_palette` (`src/ui/keys.rs` tests) at the command scope so the existing palette tests keep their meaning. Verify: `cargo t-gpui -E 'test(/palette/)'` passes with no test body changed other than the helper, the new `toggle_palette` scope argument, the `PaletteMode::Search` rename and the `>` prefix in the one test that types into the palette (DEV-1).
- [x] 1.5 Check `crates/querymt-gpui`: `cargo check -p querymt-gpui`, `cargo t-gpui -E 'test(/palette|scope/)'`, `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui`.

## 2. Command and slash scopes

- [x] 2.1 Split `QmtApp::palette_groups` by scope: extract `slash_group`, drop the Sessions group from the command scope, and build the slash scope from `slash_group` alone (design D3). Covers `command-palette` / Typing the command prefix, Slash after the command prefix, The prefix is not matched, A session title does not hide a command, Command scope with no search, Slash scope lists commands only, Subcommand found by its words; `slash-commands` / A session never outranks a command, No search, No session open, A command outranks an action, An action outranks the commands. Verify:
  - new tests `typing_the_command_prefix`, `slash_after_the_command_prefix`, `the_prefix_is_not_matched`, `a_session_title_does_not_hide_a_command`, `command_scope_with_no_search`, `slash_scope_lists_commands_only`, `subcommand_found_by_its_words` (the composer holds `/worktree create ` and has focus), `a_session_never_outranks_a_command`;
  - the existing `filter_palette` tests for the group order pass with the Sessions group removed from their fixtures.
- [x] 2.2 Build and filter the groups once in `QmtApp::render_palette`, keep the targets in `QmtApp::palette_rows`, and make `highlighted_target` and `sync_theme_preview` read it (design D3). Verify: the existing Tab tests (`palette_fills_the_composer_for_a_command_with_input`, `palette_lists_worktree_subcommands`) and the theme preview tests pass unchanged; a test `palette_rows_are_built_once_per_frame` counts builds with a `#[cfg(test)]` counter over one keystroke followed by Tab.
- [x] 2.3 Add the placeholders and the slash scope's two empty-state lines in the footer (design D7). Covers `command-palette` / Slash scope without a session, Slash scope with a session without commands. Verify: tests `slash_scope_without_a_session` and `slash_scope_with_a_session_without_commands` assert the `palette-empty` selector is drawn, the text `QmtApp::empty_line` gives it (a debug selector yields bounds only), and no rows (DEV-4).
- [x] 2.4 Check `crates/querymt-gpui`: `cargo t-gpui -E 'test(/palette|slash|scope/)'`, `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui`.

## 3. Session scope

- [x] 3.1 Add `Nav::shown` and update it in `QmtApp::sync_route` (design D5). Verify: unit test `shown_order_moves_the_session_to_the_front` in `src/ui/nav.rs` (A, B, A gives A, B; the list never exceeds 100 keys).
- [x] 3.2 Add `QmtApp::session_rows` with the order of design D5 and the 50-row cap, and build the session scope's group from it with description, mark and keywords (design D4). Covers `command-palette` / Sessions only, Session outside the sidebar is listed, Archived session is marked, Agent named with two agents, Most recently shown first, Order after a restart, More sessions than rows, Deleting the prefix returns to sessions. Verify: tests `sessions_only`, `session_outside_the_sidebar_is_listed`, `archived_session_is_marked`, `agent_named_with_two_agents`, `most_recently_shown_first`, `order_after_a_restart` (a fresh `QmtApp` over preferences with `recent_sessions`), `more_sessions_than_rows`, `deleting_the_prefix_returns_to_sessions`.
- [x] 3.3 Rank session searches with `search::rank_tiered` (title; workspace and agent as keywords) over all sessions before the cap. Covers `command-palette` / Title before workspace, Equal matches keep the recent order, No session matches. Verify: tests `title_before_workspace`, `equal_matches_keep_the_recent_order`, `no_session_matches` (the `palette-empty` line names `>`).
- [x] 3.4 Generalise `theme_highlight` to `palette_highlight` and set it for the session scope (design D6). Covers `command-palette` / Return to the previous session, No session shown, Only the shown session. Verify: tests `return_to_the_previous_session` (Cmd+P, Enter shows A), `no_session_shown`, `only_the_shown_session`; the theme list's highlight tests pass unchanged.
- [x] 3.5 Add the prefix hint line and make Tab a no-op on session rows. Covers `command-palette` / Hint in the session scope, Hint line follows the scope, Pick a session with Enter, Tab on a session row. Verify: tests `hint_in_the_session_scope`, `hint_line_follows_the_scope`, `pick_a_session_with_enter`, `tab_on_a_session_row`.
- [x] 3.6 Measure the session scope with 5,000 sessions in the store: one `render_palette` build and filter for a three-word search. Verify: an ignored test `session_scope_with_5000_sessions` (`--run-ignored only`) prints the time; record it in this task. Above 4 ms in a release build, rank on label only until the search has two characters and record that in design D4. Measured: 3.5-3.8 ms per build and filter in a release build (4 runs; 102 ms in a debug build), below 4 ms, so the rule is not triggered and D4 is unchanged.
- [x] 3.7 Check `crates/querymt-gpui`: `cargo t-gpui`, `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui`.

## 4. Documentation

- [x] 4.1 Update the shortcut list in the header of `src/ui/keys.rs`, the "command palette" doc comments in `src/ui/keys.rs` and `src/ui/mod.rs`, and the keys and palette sections of `knowledge/ui.md` (scopes, prefixes, `Nav::shown`, one build per frame), and the Settings > Keyboard shortcuts list in `src/ui/settings.rs` (DEV-7). Verify: `rg -n "Ctrl/Cmd\+P" src knowledge` shows no text that still calls Cmd+P the command palette.
- [x] 4.2 Add a `CHANGELOG.md` Unreleased "Changed" entry marked **BREAKING** (keyboard): Cmd/Ctrl+P switches sessions, Cmd/Ctrl+Shift+P or `>` runs commands, `/` lists slash commands. Verify: the entry names all three.

## 5. Integration

- [x] 5.1 Build the web target, which shares the bindings: `cargo check -p querymt-gpui --target wasm32-unknown-unknown`. No other package depends on the changed code (`cargo tree -i querymt-gpui --workspace --depth 1`).
- [x] 5.2 By hand in `cargo r-gpui` against a local `qmtcode`:
  - Cmd+P, Enter toggles between the last two sessions;
  - Cmd+P, `/worktree cre`, Enter prefills the composer while a session titled "create worktree" exists;
  - Cmd+Shift+P, type `theme`, Enter, Esc restores the theme;
  - run the GPUI Kit design review checklist on the session rows, the hint line and the empty states in a light and a dark theme.
- [x] 5.3 Validate the change: `openspec validate gpui-palette-quick-open --strict`.

## Workflow follow-up

- If `gpui-session-family-navigation` lands first, apply design D8 here (Related group first in the session scope, `listed()` in `session_rows`); if it lands second, add those two points to its tasks.
- Archive independently of `gpui-mode-models`.
