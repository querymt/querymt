# Proposal: Diff viewer in QueryMT Desktop

## Why

The diffs QueryMT Desktop (`querymt-gpui`) shows are slow and hard to read:

- **The turn changes panel hogs the CPU and GPU on a large turn.** On every render, and on every scroll step, it re-diffs every change twice and builds several elements per line for every file. A turn that writes a large file makes the whole window sluggish while the panel is open.
- **Diff lines have no syntax colours.** Code everywhere else in the app is highlighted: Markdown fences and read output both are.
- **Several edits of one file in a turn are shown as separate blocks** ("Change 1 of N"), even when the app has enough text to show what the turn did to the file as a whole.

GPUI Kit 0.12, which the app already depends on, ships a read-only, virtualized diff component modelled on Pierre's Diffs (diffs.com). It provides:

- pinned file headers;
- syntax highlighting and word-level change marks, prepared off the UI thread;
- unified and split layouts;
- folding of unchanged context;
- line selection and copy.

Using it removes most of the hand-written diff UI instead of tuning it.

## What Changes

- **Turn changes panel:** shown with the kit's diff viewer:
  - rows are virtualized, so only visible lines are laid out;
  - patches are prepared once per turn content and reused while scrolling;
  - the file header stays pinned while its file scrolls;
  - long unchanged runs fold, and a click unfolds them.
- **Syntax colours** in every diff, chosen from the file's language, with the same colours as code blocks and read output. They follow theme changes.
- **Word-level change emphasis** inside changed lines.
- **Unified or split layout**, chosen in the panel header and remembered across restarts with the app's other preferences.
- **One net diff per file** when the turn's edits of that file can be composed from the text the app has. Otherwise each edit stays a separate section, as today.
- **Edit cards in the transcript** (edit, multiedit, replace_symbol, write_file and agent-sent diffs) use the same viewer at the card's current fixed height, with colours and word marks.
- **Bounded cost:** colouring and word emphasis are skipped above size limits. Showing the diff never depends on colours being ready.
- Patch text for the viewer is built with the `diffy` crate. `diffy`'s `apply` composes successive edits of one file.

## Non-goals

- Editing, staging, reverting or commenting on diff lines (the viewer is read-only).
- Diffs of a whole session or across turns, a Git working-tree view, or comparing against the repository's HEAD.
- Rendering other tool results (shell, search, MCP, `/worktree` replies). That is `gpui-tool-cards`.
- Changing what the agent sends: ACP diff content, edit receipts and session storage are unchanged.
- Merge-conflict display, although the component supports it.

## Capabilities

### New Capabilities

- `desktop-diff-view`: how QueryMT Desktop shows file changes:
  - the turn changes panel and the edit cards in the transcript;
  - layout, syntax colours, word emphasis, folding, line numbers and composition of multiple edits;
  - responsiveness limits.

### Modified Capabilities

None. No existing spec covers the desktop diff display.

## Impact

- **Packages:** `querymt-gpui` only (desktop and the `wasm32-unknown-unknown` web build).
  - Its CI-checked feature sets are unchanged.
  - No other package's code changes.
- **New dependency:** `diffy` 0.5 (MIT OR Apache-2.0, pure Rust, `no_std` by default), crate-local in `querymt-gpui`.
  - `querymt-gpui` is excluded from hakari, so the workspace-hack does not change.
  - `similar` remains for line statistics.
- **gpui-kit:** the app starts using `gpui_kit::component::diff` from the already pinned 0.12.0, with the `syntect` feature already enabled. No version or feature change.
- **App preferences:** a new persisted preference for the diff layout (unified or split). An absent value means unified. Existing preference files load unchanged.
- **No change to:** ACP payloads or typeshare types, agent TOML config, hooks, middleware, the session DB, the Extism plugin contract, Python or mobile bindings.
- **Golden session files** are unaffected, because projected rows do not change. Turn-diff and edit-card UI tests are updated.
