# Design

All paths are relative to `crates/querymt-gpui`.

## Context

See proposal.md for the motivation. What the approach builds on:

- One palette overlay: `QmtApp::render_palette` and `QmtApp::palette_view` (`src/ui/keys.rs`), drawn with the kit's `Command` over `QmtApp::palette: Entity<CommandState>` with `filterable(false)`. The app builds the rows itself in `QmtApp::palette_groups` and ranks them in `filter_palette`.
- One binding, `ToggleCommandPalette` on `cmd-p` / `ctrl-p` (`keys::init`), handled by `QmtApp::toggle_palette`. Nothing is bound to `cmd-shift-p` / `ctrl-shift-p`.
- `PaletteMode` (`Commands`, `Themes { restore }`) says whether the list is the commands or the theme list. `QmtApp::close_palette` is the single way out and restores an unconfirmed theme.
- The Sessions group is built from `QmtApp::sidebar_sessions` (pinned and open sidebar sessions). `AgentsStore::all_sessions` (`src/store.rs`) returns the sessions of connected agents, filtered by `Prefs::shows_node` for mesh peers; `SessionSummary::root` marks top-level ones.
- `filter_palette(self.palette_groups(cx), &query)` runs in `palette_view`, in `highlighted_target` (every Tab) and in `sync_theme_preview`. Each run builds every entry again.
- Matching is `search::rank_tiered` (`src/search.rs`): label fields first, keyword fields ranked below. Its normalisation treats `/` as a separator.
- `QmtApp::sync_route` (`src/ui/nav.rs`) runs once per frame and knows the session the main window shows (`Route::Session`, `SessionPane::main_key`).
- `Prefs::recent_sessions` holds recently opened root sessions, newest first, written by `AgentsStore::remember_recent_session` only when a session is first loaded, not each time it is shown again.

## Goals / Non-Goals

**Goals:**

- One overlay and one row pipeline for all scopes; the scope is a pure function of the search text.
- A session can never outrank a command, and a command can never outrank a session.
- Typing stays instant with every session listed.

**Non-Goals:**

- A second overlay, a new kit component, or changes to `CommandState`.
- Persisting the "last shown" order, or changing `Prefs::recent_sessions`.
- Rewording the slash-commands requirements: "the command palette" there means the command scope.

## Decisions

### D1. The scope is derived from the search text

A pure function `scope_of(query: &str) -> (Scope, &str)` in `src/ui/keys.rs` returns the scope and the text to match:

```mermaid
flowchart LR
    Q[search text, leading spaces dropped] --> A{starts with '>'}
    A -- yes --> B[drop '>', then spaces]
    A -- no --> C{starts with '/'}
    B --> D{starts with '/'}
    D -- yes --> S[Slash, rest after '/']
    D -- no --> M[Commands, rest]
    C -- yes --> S
    C -- no --> N[Sessions, whole text]
```

`PaletteMode::Commands` is renamed `PaletteMode::Search` (the scoped list); `PaletteMode::Themes` is unchanged and ignores prefixes, as today. No scope is stored, so deleting `>` returns to sessions without any state to reset.

*Alternative:* a stored `PaletteMode::Sessions` beside `Commands`, with `>` handled as a key. It needs a rule for every edit that adds or removes the prefix (paste, select-all, undo) and was rejected.

### D2. Two actions, one handler

`ToggleCommandPalette` stays the name of the command-scope action and moves to `cmd-shift-p` / `ctrl-shift-p`. A new action `ToggleSessionSwitcher` takes `cmd-p` / `ctrl-p`. Both call `QmtApp::toggle_palette(scope, …)`:

- closed: open, `set_query("")` or `set_query(">")`, focus;
- open in the theme list: `close_palette` (today's behaviour, which restores the theme);
- open and `scope_of(query).0` equals the action's scope: `close_palette` and `restore_focus`;
- open in another scope (the slash scope counts as another scope for both): set the query to the action's prefix.

`set_query(">")` must leave the cursor after the `>`. Task 1.3 checks this against the kit and, if the kit selects or places the cursor at 0, moves it with the input's own API in the same update.

Escape with only a prefix typed (`>`, `> `, `>/`, `/`; the text `scope_of` leaves to match is empty) closes the palette: a `capture_action` for the kit's `Cancel` on the palette card does it, because the kit's Escape would first clear the `>` and leave the palette open in the session scope. A longer search keeps the kit's two-step Escape; the theme list is unchanged (DEV-2).

### D3. Rows are built per scope, once per frame

`palette_groups` is split by scope:

- `Scope::Commands`: Actions, Slash commands, Go to. This is today's body without the Sessions group.
- `Scope::Slash`: the Slash commands group only, built by the same code (extract the group into `slash_group(&self, cx) -> Option<PaletteGroup>`), so labels, marks, dimming, Tab and unavailable reasons cannot drift.
- `Scope::Sessions`: one group, see D4.

In code, `palette_groups(cx)` keeps its signature and returns the command scope's groups (or the theme list); `scoped_groups(query, cx)` picks the scope from the query and filters, with `session_groups` building the session scope (DEV-5).

`render_palette` (which has `&mut self`) builds and filters the groups once, and keeps the result's targets in a new field `QmtApp::palette_rows: Rc<Vec<Vec<PaletteTarget>>>`. `palette_view` takes the groups as an argument; `highlighted_target` and `sync_theme_preview` read `palette_rows` instead of rebuilding. The `on_query` callback already notifies, so the cache is always one frame fresh, which is what `on_confirm` already relies on.

*Alternative:* a cache keyed by the query string. Store changes (a session finishing, a command becoming available) would need their own invalidation; rebuilding once per frame is simpler and already cheap.

### D4. Session rows

`QmtApp::session_rows(&self, cx) -> Vec<&SessionSummary>` (borrowed, so no summary is cloned per frame; DEV-5) returns `AgentsStore::all_sessions()` filtered by `SessionSummary::root`, in the order of D5. Each becomes a `PaletteEntry`:

- label: `display_title()`;
- description: `workspace_name(&s.cwd)`, plus ` · <agent name>` when `AgentsStore::connected_ids().len() > 1`;
- mark: `Resolved` or `Archived` (not `dim`: `dim` means the row does nothing, and these rows open);
- keywords: workspace name, agent name;
- target: `PaletteTarget::Session`, as today, run by `open_summary`.

With an empty search the group is truncated to 50 rows after ordering. With a search, `rank_tiered` runs over all of them and the result is truncated to 50. Its stable ranking keeps the D5 order among equal matches, which is the picker-search rule "Items that match equally well keep their original order".

`gpui-session-family-navigation` replaces `root` with its `listed()` rule everywhere sessions are listed; that applies here unchanged.

### D5. Order: last shown, then recently opened, then updated

A new in-memory list `Nav::shown: Vec<SessionKey>` (`src/ui/nav.rs`), most recent first. `sync_route` moves the key of the session shown to the front when the route is `Route::Session` and the key is not already first. It is capped at 100 keys.

`session_rows` sorts by the tuple:

1. position in `Nav::shown` (absent: after all present);
2. position in `Prefs::recent_sessions` (absent: after all present);
3. open before resolved or archived;
4. `updated_at`, newest first.

*Alternatives:* bumping `Prefs::recent_sessions` on every show would reorder the Sessions page's Recent group and write preferences on every switch; rejected. Using the back/forward history (`Nav::history`) would mix in pages and drop entries when the user goes back and then elsewhere; rejected.

### D6. The highlight starts on the previous session

The theme list already sets its highlight after the rows exist (`render_palette` defers `CommandState::set_selected_index`). The session scope does the same through a field `QmtApp::palette_highlight: Option<(usize, usize)>`, generalising `theme_highlight`:

- set when the palette opens in the session scope, and when a query change makes the session scope's text empty again;
- value: row 0 unless the first row is `SessionPane::main_key` on `Page::Session` and a second row exists, then row 1;
- taken by the next `render_palette`.

With a search, nothing is set and the kit's own reset to the first row applies.

### D7. Placeholder, hint line and empty states

- Placeholder by scope: "Search sessions…", "Search actions, commands and pages…", "Search slash commands…". The theme list, which had shared the commands placeholder, reads "Search themes…" (DEV-3).
- The footer closure in `palette_view` already draws the Enter/Tab hint. It gains two cases, in this priority: the Enter/Tab hint; the empty-state line for the scope (no session matches and `>` searches commands; slash commands need an open session; the session has no commands; the two slash lines show whenever the slash scope has no Slash commands group, whatever follows `/`, DEV-6); the prefix line (`>` commands · `/` slash commands) in the session scope with an empty search. Each has a `debug_selector` for tests (`palette-key-hint` exists; add `palette-empty`, `palette-scope-hint`).

The footer is used rather than the kit's empty slot so that the three lines share one place and one text style.

### D8. Order of landing with `gpui-session-family-navigation`

That change adds a "Related" group to "Cmd+P" and lists forks. Neither change depends on the other. Whichever lands second:

- puts the Related group first in the session scope (it lists sessions);
- applies D6 within the group that follows Related when Related is shown, since Related never contains the shown session;
- uses `listed()` in D4.

This is recorded in both changes' task lists by the second one to land; no spec text conflicts ("Cmd+P" there stays the session scope's key).

## Risks / Trade-offs

- [Muscle memory: Cmd+P no longer lists actions] → The hint line names `>` and `/`, and Cmd+Shift+P is the editor convention. CHANGELOG entry under Unreleased.
- [Web: the browser keeps Ctrl+Shift+P (Firefox private window) or Ctrl+P (print) when the canvas does not have focus] → Unchanged for Ctrl+P; commands stay reachable with `>`.
- [A user searches a session whose title starts with `>` or `/`] → The prefix is scope syntax; such a session is found by any other part of its title. Accepted.
- [`Nav::shown` is lost on restart] → The order falls back to `Prefs::recent_sessions`, which persists.
- [Listing every session with thousands of sessions] → One build per frame (D3), ranking is the existing matcher over two short fields per session, output capped at 50 rows. Task 3.6 measures 5,000 sessions.
- [The existing palette tests open the palette through `toggle_palette` and expect commands] → Their helper `open_palette` opens the command scope; the tests themselves stay as they are.

## Migration Plan

No data migration. The change ships in one release; rollback is reverting it.
