# Proposal: Readable tool and command results in QueryMT Desktop

## Why

In QueryMT Desktop (`querymt-gpui`), only a few tool calls get a designed card: edits, shell, read, fetch, skills and delegations. Everything else falls through to a generic view:

- the arguments are printed with `serde_json::to_string_pretty` under "Parameters";
- the result is plain uncoloured text under "Result".

That covers search, glob, ls, find_references, index, knowledge and history tools, every MCP tool, and every failed call. Native `/worktree` replies are the agent's JSON response, indented and printed as text. The shell card is plain too:

- stdout and stderr are merged into one block;
- the whole block turns red on failure;
- a long output shows its first lines, though errors and summaries are at the end;
- terminal escape sequences show up as noise.

The app already has syntax colouring, and GPUI Kit's description list, tree and badge components. With these, most of this can be presented instead of dumped.

## What Changes

**Shape detection**
- A result's shape is decided once, when it arrives. The card picks its presenter from the tool's ACP `kind` first, then the tool name, then that shape. So MCP and third-party tools get sensible views without per-tool code.

**Arguments**
- Shown as a list of labelled values instead of a JSON dump:
  - short strings and numbers inline;
  - multi-line strings as code blocks;
  - nested objects and arrays as coloured JSON.

**Generic results by shape**
- **JSON:** coloured and indented. A flat object of scalars is shown as labelled values, and large nested JSON as a collapsible tree.
- **Unified patch** (for example `git diff` output): shown with the diff view from `gpui-diff-viewer`.
- **Plain text:** as today, with terminal colours applied and escape sequences removed (below).

**Search results** (search_text, find_references and grep-like output)
- Grouped by file, each file under a header with its hit count.
- Line numbers in a gutter; matched lines distinguished from context lines.
- Lines coloured by the file's language; literal queries highlighted.

**File lists** (glob, ls)
- A compact list with a file-type icon, the directory part dimmed, and the tool's count summary.

**Shell card redesign**
- **Header:** an exit-status chip on failure; a running indicator while running.
- **Collapsed failed call:** its last stderr line as a preview.
- **Command:** bash-coloured with its own copy button; the working directory is shown when it differs from the session's.
- **Output:**
  - shown from the end, with "N earlier lines" to reveal the start;
  - stderr marked with a tinted gutter instead of colouring everything red;
  - a footer with stdout/stderr line counts, a wrap toggle and copy.

**Terminal output**
- ANSI colour and style sequences in shell and tool output are rendered as colours.
- Carriage-return progress lines and erase-line sequences are collapsed to what a terminal would finally show.
- Other escape sequences are removed. This uses the `anstyle-parse` crate.

**Failed calls**
- The error is shown first, in an error block, with the arguments below it.

**`/worktree` replies**
- Shown as cards instead of indented JSON:
  - **list:** a table of workspaces (branch, lifecycle, project, owner);
  - **status:** state badges (dirty or clean, registered, checkout present), the branch head and the uncommitted and untracked files;
  - **result, publish, merge:** commits (short hashes), changed paths with kind badges, and the integration warning as an alert;
  - **create, handoff, archive, remove, recover:** a short summary.
- Unknown commands and unparseable replies fall back to coloured JSON.
- **BREAKING (display only):** this replaces the slash-commands rule that JSON command output is shown indented.
- Copy still copies the agent's reply text.

## Non-goals

- Changing the diff display. That is `gpui-diff-viewer`, which this change builds on for patch-shaped output.
- Changing what tools, the agent or `/worktree` send. No ACP, typeshare or tool output format changes. In particular, `/worktree` response types stay in `querymt-agent-services`, and the app reads the reply's JSON leniently.
- Todo and task tools (`todowrite`, `todoread`, `create_task`): already shown by the plan popover and quick-panel bar.
- Read, fetch, skill and delegation cards, which already have designed views.
- A terminal emulator, and interactive session terminals. That is the separate `add-session-terminals` work. This change only renders captured output.
- Opening files from paths in tool output. The workspace may be on another machine, and the app has no file-open path today.
- A run duration for shell calls (needs a tool output change).
- Session-level panels that collect results across turns.

## Capabilities

### New Capabilities

- `desktop-tool-results`: how QueryMT Desktop presents tool call arguments and results in the transcript:
  - shape detection and presenter choice;
  - JSON, search hits, file lists and the shell card;
  - terminal escape handling;
  - failed calls.
- `desktop-worktree-replies`: how QueryMT Desktop presents native `/worktree` command replies as structured cards, with a fallback.

### Modified Capabilities

- `slash-commands`: requirement "Action commands in the conversation". JSON command output is no longer only indented. `/worktree` replies use the structured cards of `desktop-worktree-replies`, and other JSON output is coloured as well as indented.

## Impact

- **Packages:** `querymt-gpui` only, on desktop and the `wasm32-unknown-unknown` web build. No other package's code changes, and no feature flags change.
- **Depends on:** `gpui-diff-viewer`, for the shared diff view of patch-shaped output. Apply that change first.
- **New dependency:** `anstyle-parse` 1.0 (MIT OR Apache-2.0, pure Rust), crate-local in `querymt-gpui`. It is already in `Cargo.lock` through clap. `querymt-gpui` is a hakari exclude, so the workspace-hack does not change.
- **gpui-kit:** starts using `description_list`, `tree` and `badge` from the pinned 0.12.0. No version or feature change.
- **Golden session files:** `/worktree` command rows change what their output field holds, so `tests/golden/session/commands-*` are regenerated with `UPDATE_GOLDEN=1` and reviewed.
- **No change to:** ACP payloads, typeshare types, agent TOML config, hooks, middleware, the session DB, the Extism plugin contract, or Python and mobile bindings.
