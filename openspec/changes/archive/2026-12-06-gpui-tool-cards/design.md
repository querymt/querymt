# Design: Readable tool and command results in QueryMT Desktop

## Context

See proposal.md, "Why". File paths below are relative to `crates/querymt-gpui` unless they name another crate.

### Where tool calls are drawn

- **Building the call.** `src/session/projection.rs` builds each `ToolCall` (`src/session.rs`) from the session core entry. `input` is the raw arguments (`entry.raw_input`). `set_output` stores the result and derives `OutputFacts` once. Today those facts are only the shell envelope (`stdout`, `stderr`, `exit_code`), merged into one `pretty` string with `[exit code N]` appended. The call then lives in an `Arc`, and the virtualized transcript's row signatures use that `Arc` pointer (`knowledge/ui.md`, "Transcript rendering").
- **Rendering.** `src/ui/session_view.rs`:
  - `attaches_to_header` decides which calls get a designed card: diffs, shell, read, fetch, skill, delegate.
  - Everything else goes to `tool_content`. It prints `serde_json::to_string_pretty(input)` under "Parameters" and `call.pretty_output()` under "Result" or "Error" through `detail_section` / `code_block`. These are plain mono text, clipped with `clipped_with_more`, which keeps the **first** N lines (`clipped`).
  - The shell branch (`is_shell`) shows `card_heading("$", cmd)` and the merged output in a `scroll_area` of `Density::terminal_block_h`. The whole block is danger-coloured when the call failed.
  - The header's exit code is `call.exit_code()`, filtered to non-zero unless in developer mode.

### Tool output formats (unchanged by this change)

These are in `crates/agent-services/src/tools/builtins`:
- **`search_text.rs`:** blocks of `path` followed by `N:text` (match) / `N-text` (context) lines and `--` between context groups, a blank line between files, and a final `(F files, M matches[, truncated])`.
- **`find_references.rs`:** `path`, then `  <type> <symbol>:<line> <text>` lines, and an optional `Results capped…` line.
- **`glob.rs`:** one path per line, then `(N matches[, truncated])`.
- **`ls.rs`:** `root/`, then one `N name` line per entry, where `N` is its depth (`0 src/`, `1 main.rs`), then `(N entries[, truncated])` (DEV-3).
- **`shell.rs`:** the JSON `{exit_code, stdout, stderr}`. It runs with pipes, not a terminal, so most programs disable colour, but progress bars and forced colours still emit escape sequences.

### `/worktree` replies

- **Server side.** `crates/agent-runtime/src/agent/handle/ext_worktree_ops.rs` (the native `/worktree` handler, `run_native_command`) sends `value.to_string()` of the typed responses in `crates/agent-services/src/worktree/ops.rs`: `WorktreeListResponse`, `WorktreeStatusResponse`, `WorktreeResultResponse`, `WorktreePublishResponse`, `WorktreeMergeResponse`, `WorktreeCreateResponse`, `WorktreeRemoveResponse`, `WorktreeRecoverResponse` and `WorktreeHandoffResponse`. They are `Serialize`-only, and the module marks their JSON shapes as "part of the ACP extension contract".
- **App side.** The projection stores the reply as `ItemKind::Command { output: indent_json(&reply.text), .. }`, and `render_command` draws it as a muted `code_block`. The golden files `tests/golden/session/commands-*` print the `Command` row.

### Available building blocks

- `src/highlight.rs` `highlight_code` (with `json` and `bash` grammars from two-face) and `src/ui/code.rs` `language_for_path` / `HighlightedLines`.
- gpui-kit 0.12.0 `description_list`, `tree` (`TreeState`), `badge` and `clipboard`.
- The diff view and `DiffState` card cache from `gpui-diff-viewer` (`src/ui/diff_view.rs`).

## Goals / Non-Goals

**Goals:**

- Every presentation decision and every parse happens once per result, in the session layer, next to `OutputFacts`. Rendering only draws prepared data.
- A presenter is chosen by ACP kind, tool name and shape, so new MCP tools need no code.
- `/worktree` cards work from the agent's existing JSON without a protocol change.

**Non-Goals:** see the proposal. Within the design:
- No change to the dedicated read, fetch, skill, delegate or edit cards. Edit cards are covered by `gpui-diff-viewer`.
- The row signature scheme does not change.

## Decisions

### D1. A `ResultView` derived once, replacing `OutputFacts`

```mermaid
flowchart LR
    A[set_output text] --> B{shell envelope?}
    B -- yes --> S[Shell: stdout/stderr runs, exit, tail]
    B -- no --> C{JSON object/array?}
    C -- yes --> J[Json: flat pairs, or tree when over 200 lines, or highlighted text]
    C -- no --> D{patch? diffy PatchSet parses}
    D -- yes --> P[Patch: text for DiffFile::parse]
    D -- no --> E{grep or references format?}
    E -- yes --> H[Search: files, lines, kinds, summary]
    E -- no --> F{path list with summary, or glob/ls?}
    F -- yes --> L[Paths: entries, depth, dir flag, summary]
    F -- no --> T[Text: ANSI-styled runs]
```

- **Where.** `src/session/result_view.rs` (new, UI-free) defines `ResultView` and `ArgsView`.
  - `ToolCall::set_output` computes `ResultView::of(name, kind, failed, text)` (DEV-1): detection never reads the arguments, and a failed call shows its error as `Text` whatever its shape. The tool name and kind break ties: kind `search` or a `search_text`/`find_references`/`grep` name admits search hits without the summary line, a `glob`/`ls` name admits a path list without its count summary, and a shell call (kind `execute`) without the envelope stays `Text` (DEV-11). When the projection marks a call interrupted (failed) after its result was set, the view is derived again.
  - The shell envelope is a JSON object with a `stdout` or `stderr` string; a JSON object with only `exit_code` is not one, so it reports no exit code (DEV-6).
  - `ArgsView::of(input)` is computed in `projection.rs` where `input` is assigned. This is the same place `synthesized_diffs` runs, before the call is wrapped in its `Arc`.
- **Contents.** `ResultView` holds prepared data only: line ranges, styles and counts, never elements. Highlight spans for JSON and hits are computed in the UI by the existing `HighlightedLines` cache (keyed by text, language and theme), so a theme change does not touch the session layer.
- **Cost.** Detection is bounded: a shape check stops at the first line that does not fit its format, and a result over 1 MiB is not parsed for a shape and falls back to text (DEV-11). This, together with the per-content computation, is the spec's "Result views are prepared once per result". A test counter in `ResultView::of` proves it.

**Alternative considered:** deciding in `render` with memoization keyed by call id. It needs a separate cache with its own invalidation, while `set_output` already is the single place output changes.

### D2. Presenter dispatch

`tool_content` becomes `tool_card(call, rc)`:

1. Calls with a dedicated view keep it (`attaches_to_header`).
2. A failed call puts the error block first (`ResultView::Text`, danger frame), then the `ArgsView` rows.
3. Otherwise the call shows the `ArgsView` rows, then the presenter for its `ResultView` variant:
   - `Json` uses `description_list` for flat pairs, `HighlightedLines("json")` for highlighted text, or a `TreeState` for large JSON;
   - `Patch` uses the diff view;
   - `Search` uses the hit groups;
   - `Paths` uses the file list;
   - `Text` uses styled runs.

The ACP kind takes priority over shape only where the kind says more than the text can: an `execute` result is never parsed into another shape, and `search` admits search hits without their summary. A shell envelope from a tool that has no dedicated shell card (an MCP tool) is drawn with the shell card's output after the arguments, and when the call failed its stdout and stderr form the error block (DEV-11). Everything else is shape-driven.

### D3. Arguments as labelled rows

- `ArgsView` holds one `(label, ArgValue)` per top-level key, in the order the agent sent them. The label comes from the existing `humanize_tool_name`.
- `ArgValue` is one of:
  - `Inline` (scalar or single-line string);
  - `Block` (multi-line string, shown as a `code_block`, with a language guessed from a sibling `path` / `file_path` argument through `language_for_path`);
  - `Json` (object or array, pretty text, highlighted as JSON).
- Rendering uses `description_list`, which holds block values (task 1.2, see the spike notes).

### D4. Terminal sequences with `anstyle-parse`

`src/session/ansi.rs` turns raw bytes into `StyledText { text: String, runs: Vec<(Range<usize>, AnsiStyle)> }`:

- **Parsing.** It drives `anstyle_parse::Parser` with a `Perform` implementation:
  - `print` appends to the current line;
  - `execute` handles `\n`, `\r` (cursor to column 0; later printed text overwrites) and `\t`, and ignores other C0 controls;
  - `csi_dispatch` handles `m` (SGR: bold, dim, italic, underline, inverse, 16, 256 and RGB colours, reset) and `K` (erase line);
  - all other CSI, OSC and ESC sequences are dropped.
- **Line model.** Each line is a `Vec<(char, style)>` cell row, with the cursor column on overwrite. This gives the final terminal look for progress bars without a screen model. Cursor movement between lines is out of scope and dropped.
- **Theme colours.** `AnsiStyle` stores palette indices, not colours. The UI maps the 16 base colours to the theme: red to `p.danger`, green to `p.success`, yellow to `p.warn`, blue to `p.accent`, others to theme-derived tints. 256 and RGB colours are used as given.
- **Where it applies.** It is used for shell stdout and stderr and for `Text` results. The copy buttons copy `text`, which has no escape sequences.

**Alternatives considered:**

- **`vte`:** the same parsing role, but `anstyle-parse` is already in the lock file and is a parser only, which is all we need.
- **`vt100` / `alacritty_terminal`:** a full screen model is not needed for captured output, and `add-session-terminals` will pick the emulator for interactive use. Once that lands, the shell card may switch to it behind `ansi.rs` without a spec change.
- **Stripping only (`strip-ansi-escapes`):** loses colours that do carry meaning, such as compiler errors.

### D5. Shell card

`ResultView::Shell` holds:
- `stdout: StyledText` and `stderr: StyledText`, plus `exit: Option<i64>`;
- `preview`: the last non-empty stderr line, else stdout's;
- line counts.

The card:

- **Header:** a spinner while running, and the danger chip `exit N` for non-zero. The developer-mode rule that shows a 0 exit code stays, as a muted chip.
- **Collapsed:** a failed call shows `preview` in one truncated danger-muted line under the header.
- **Command:** a `card_heading` with `HighlightedLines("bash")` and a copy button. `workdir` is shown when it differs from `rc.cwd` after `workspace_relative`.
- **Output:** tail-first.
  - The card draws the last `line_cap` lines of stdout followed by stderr, and the hidden-count control `earlier_lines` reuses `more_key` / `line_cap`, reading "N earlier lines" (DEV-11).
  - Stdout lines are drawn, then stderr lines with a 2 px `p.danger` tinted gutter mark.
  - The block is never danger-coloured as a whole.
- **Footer:** the counts, a wrap toggle (expanded-set key `wrap:<id>`; output is unwrapped with horizontal scroll by default, the key present means wrapped, and the command is always wrapped, DEV-5) and a copy button for stdout then stderr.

The `scroll_area` height stays `Density::terminal_block_h`.

### D6. Search hits and path lists

- **Search parsing.** It accepts the search_text block format and the find_references format. Each file gives `SearchFile { path, hits: Vec<Hit { line, text, kind: Match | Context | Gap, label: Option<String> }> }`, where `label` carries the reference type and symbol. The summary or "Results capped" line is kept verbatim.
- **Search rendering:**
  - a file header with the `workspace_relative` path and the match count;
  - a gutter with line numbers;
  - match lines in `p.text` and context lines in `p.muted`, with `--` gaps drawn as a thin dashed divider;
  - lines highlighted with `HighlightedLines(language_for_path(path))`.
- **Query highlight.** It applies when the call's `fixed_strings` is true or the `pattern` contains no regex metacharacters (`.*+?()[]{}|^$\`). All occurrences are found by literal search per matched line (ignoring ASCII case when the call's `case_insensitive` is true) and drawn as background spans over the syntax colours. No regex crate is added.
- **Paths:**
  - glob lines become flat entries;
  - ls lines become entries with a depth from their numeric prefix, a dir flag from a trailing `/`, and the root line as a header;
  - icons come from the file extension (the same mapping as the existing `IconName::FileCode` use, extended for common types) and `Folder` for directories.

### D7. JSON results

- **Flat object:** an object with only scalar values becomes a `description_list`.
- **Up to 200 lines:** otherwise, when the indented form has at most 200 lines, it is highlighted text clipped by the density's output lines with "Show N more lines".
- **Large JSON:** above 200 lines it becomes a `Tree` over a `TreeState`, kept per call in `SessionPane.result_trees`. This is the same lifetime as `diff_cards` in `gpui-diff-viewer`: created on expand, dropped on collapse or when the session changes.
  - Tree items are built from the `serde_json::Value` held in the `ResultView` when the card expands, all at once: the kit `TreeItem` holds its children, so they cannot be lazy (DEV-7). A container lists at most 1000 children, then a `… N more` leaf. Top-level entries are listed and nested entries collapsed, and each leaf is `key: value`. A call whose result changes gets a new tree.

### D8. `/worktree` cards from the reply JSON

- **Decoding.** `src/session/worktree_reply.rs` (new, UI-free) decodes the reply text by subcommand, the first word of the command's arguments, into `WorktreeReply`:
  - `List(Vec<Workspace>)`, `Status(Status)`, `Result(ResultReply)`, `Publish(..)`, `Merge(..)`;
  - `Summary(Vec<(label, value)>)` for create, handoff, archive, remove and recover;
  - `Json(Value)` as the fallback.
- **Field names.** They mirror `crates/agent-services/src/worktree/ops.rs`. The decoder is lenient: it uses `serde_json::Value` lookups with optional fields, and a missing required field (for example `workspaces` for list) yields `Json`. The fixture in the current golden file, `{"worktrees": []}`, is not the real shape and becomes the `Json` fallback case. Its golden output is regenerated and a real-shaped case is added.
- **Storage.** `ItemKind::Command` gains `reply: Option<Arc<WorktreeReply>>`, set in `projection.rs` next to `indent_json` for a reply without an error code: decoded by subcommand for `name == "worktree"`, and `WorktreeReply::Json` for any other command whose reply is a JSON object or array, so the coloured JSON of other commands is also decided once (DEV-4). `output` keeps the indented text, which is what copy uses.
- **Rendering.** `render_command` draws `reply` when present:
  - a `table` for list;
  - state badges drawn as the app's `kit::tone_chip` / `kit::chip` pills (the kit `Badge` is a count/dot decoration, DEV-2), plus file lists for status;
  - result entries with `short_sha` (7 characters), changed paths with kind pills, and warnings as the kit `Alert` (warning variant) for result, publish and merge;
  - a `description_list` for `Summary`;
  - highlighted JSON for `Json`.

  Failed replies keep today's text.

**Alternative considered:** moving the response DTOs into `querymt-agent-protocol-types` as `Deserialize` types shared by agent and app. That is the cleaner contract, but it widens a display change to three agent crates. The lenient decoder plus the golden tests catch shape drift. Promoting the DTOs can be done later without a spec change.

### D9. Patch-shaped output

- `ResultView::Patch` is chosen when `diffy::patch_set::PatchSet::parse(text, ParseOptions::gitdiff())` yields at least one file and no error. It falls back to `ParseOptions::unidiff()` for plain `---`/`+++` patches.
- The text is then handed to `DiffFile::parse` and rendered with `gpui-diff-viewer`'s card at `diff_block_h`.

## Spike notes (task 1.2, gpui-kit 0.12.0)

Read from the pinned crates; the visual check in the quick panel is task 5.3 (needs a human).

- **`description_list`** (D3, D7): `DescriptionList::horizontal()` unbordered paints no fill and no border. Labels and values accept `AnyElement`, so block values (code blocks, JSON) fit. Used for arguments, flat JSON and `/worktree` summaries.
- **`table`** (D8): the stateless `Table` / `TableRow` / `TableCell` elements are used for the workspace list, not the entity-backed `DataTable`. Fills inside the command row are to be checked in 5.3.
- **`tree`** (D7): `tree(state, render_item)` over `TreeState` and `TreeItem` (gpui-base). It is a virtualized list with `size_full`, so it needs a fixed-height parent (the read block height). `TreeItem` holds its children, so it is built eagerly on expand (DEV-7).
- **`badge`** (D8): `Badge` is a count or dot decoration that wraps another element, not a text pill. The app's `kit::tone_chip` / `kit::chip` are used (DEV-2).
- **`alert`** (D8): `Alert::warning(id, text)` is used for integration warnings. It paints its own tinted fill; it is used in the command row (not inside an attached tool card), so "One fill per card" does not apply. To be checked over the quick panel material in 5.3.

## Risks / Trade-offs

- **[Misclassifying arbitrary text as search hits or paths]** → Strict format checks: every non-empty line must match, and summary lines must match their exact formats. Path lists need a tool name of `glob`/`ls`, kind `search`, or the count summary. Tests include near-miss texts (log lines with `12:` prefixes) that must stay text.
- **[`/worktree` JSON shape drifts on the agent side]** → The lenient decoder falls back to coloured JSON instead of breaking. Golden tests use real-shaped replies captured from `ops.rs` serialization.
- **[ANSI mapping looks off in some themes]** → The 16 colours map to semantic palette entries, and the visual check (task 5.3) covers dark and light themes.
- **[`description_list` / `Tree` styling clashes with "One fill per card"]** → The same spike approach as `gpui-diff-viewer` D7: transparent fills inside cards, checked in the quick panel.
- **[Golden churn]** → Limited to `commands-*`, where `Command` gains `reply`. It is reviewed as part of this change.

## Migration Plan

There is no data or preference migration, and older sessions render with the new cards on load. Rollback is reverting the change.
