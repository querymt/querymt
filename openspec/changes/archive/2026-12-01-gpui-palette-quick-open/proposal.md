# Proposal

## Why

In QueryMT Desktop (querymt-gpui), Cmd/Ctrl+P is one list of actions, slash commands, pages and sidebar sessions, and the group with the best-scoring row goes first. A session whose title contains the words typed therefore outranks the command the user is after: with a session titled "new worktree for X" open in the sidebar, typing `worktree new` puts the Sessions group above the slash commands, and Enter opens the session. Editors separate the two for this reason (quick open on Cmd+P, commands on Cmd+Shift+P, `>` to switch). Sessions are this app's files.

## What Changes

- **Cmd/Ctrl+P switches sessions.** It opens the palette with an empty search, listing sessions only: every top-level session of the connected agents, most recently shown first, not just the sidebar's. The highlight starts on the most recent session other than the one shown, so Cmd+P, Enter returns to the previous session.
- **Cmd/Ctrl+Shift+P runs commands.** It opens the same palette with `>` typed. That scope lists Actions, Slash commands and Go to, and never sessions.
- **The search's first character sets the scope.** No prefix: sessions. `>`: commands. `/` (alone or after `>`): the open session's slash commands and their subcommands only. Deleting the prefix returns to sessions. The placeholder and a hint line name the prefixes.
- **Pressing a palette shortcut while the palette is open** closes it when it shows that shortcut's scope, and switches to that scope otherwise.
- **Session search** matches the title and, counting for less, the workspace and the agent. Rows show the workspace and mark resolved and archived sessions. At most 50 rows are shown.
- **BREAKING** (keyboard): Cmd/Ctrl+P no longer lists actions, pages or slash commands until `>` or `/` is typed. They move to Cmd/Ctrl+Shift+P.
- The palette's rows are built once per search and frame instead of once per reader, so listing every session does not slow typing.

## Non-goals

- No file quick-open, no symbol search, no other prefixes (`@`, `:`, `#`).
- No change to the theme list ("Select theme…"), to what picking a row does, or to the slash command rows themselves (labels, descriptions, Tab, unavailable reasons).
- No change to the quick panel's session picker (Cmd/Ctrl+K) or its keys.
- No listing of forks: the palette lists the sessions the app lists. `gpui-session-family-navigation` extends that set to forks and adds its "Related" group; it is not part of this change.
- No change to the sidebar, the Sessions page or the Recent group's order.
- No user-configurable key bindings.

## Capabilities

### New Capabilities

- `command-palette`: how the main window's palette opens, which scope its search shows (sessions, commands, slash commands), and how the session scope lists, orders and searches sessions.

### Modified Capabilities

- `slash-commands`: "Palette groups follow the best match" no longer names a Sessions group, since the commands scope has none.

## Impact

- Package: `querymt-gpui` only (native and `wasm32-unknown-unknown`); no feature flag changes. Code: `src/ui/keys.rs` (bindings, scope parsing, session rows, one-pass filtering), `src/ui/mod.rs` (palette state), `knowledge/ui.md`.
- No change to public Rust API, config, hooks, middleware, ACP or provider wire shapes, the Extism plugin contract, the session DB schema, Python bindings or typeshare types. Preferences on disk are unchanged.
- querymt-desktop follow-up: none.
- Web build: a browser may keep Ctrl+Shift+P (Firefox opens a private window). Commands stay reachable there with Ctrl+P and `>`.
- In-flight changes touching the same code:
  - `gpui-session-family-navigation` (not started) adds a "Related" group and forks to "Cmd+P". Both fit the session scope; whichever lands second places the Related group first in the session scope and applies the highlight rule after it (design D8).
  - `quick-panel-everyday-actions` adds slash-command requirements only; no overlap.
