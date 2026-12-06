# desktop-tool-results Specification

## Purpose

Presents the arguments and results of tool calls in the QueryMT Desktop transcript (desktop and web builds) as readable views suited to their content, instead of raw JSON or text dumps. It covers search hits, file lists, JSON, patches, shell output and failed calls.

## Requirements

### Requirement: Presenter follows the tool kind, name and result shape
An expanded tool card without a dedicated view SHALL pick its result view from, in order: the tool call's ACP kind, the tool name, and the shape of the result text. It SHALL fall back to plain text. The shapes are a JSON object or array, a unified patch, grep-style search output and a path list. A result larger than 1 MiB SHALL be shown as plain text without being parsed for any of these shapes; only the JSON envelope of the shell tool, whose output the agent bounds, SHALL still be read past that size. Results within the limit SHALL keep the detection order above.

#### Scenario: MCP tool returning a JSON object
- **GIVEN** an MCP tool call `github__get_issue` with kind `other` whose result is the JSON object `{"number": 7, "title": "Crash", "labels": ["bug"]}`
- **WHEN** the user expands its card
- **THEN** the result is shown as JSON with syntax colours, not as plain text

#### Scenario: Search kind with grep-style output
- **GIVEN** a tool call of kind `search` whose result is `src/a.rs\n12:let x = 1;\n(1 file, 1 matches)`
- **WHEN** the user expands its card
- **THEN** the result is shown as search hits grouped under `src/a.rs`

#### Scenario: Unrecognised text stays text
- **GIVEN** a tool call whose result is `Done.`
- **WHEN** the user expands its card
- **THEN** the result shows `Done.` as text

#### Scenario: Result over the size limit
- **GIVEN** an MCP tool call whose result is a JSON object of 2 MiB
- **WHEN** the user expands its card
- **THEN** the result is shown as plain text, not as JSON or a tree

### Requirement: Arguments are shown as labelled values
A tool card's arguments SHALL be shown as one row per top-level argument: a humanised label, then the value. A single-line string, number, boolean or null SHALL be shown inline. A multi-line string SHALL be shown as a code block. An object or array SHALL be shown as coloured, indented JSON. A call without arguments SHALL show no arguments section. The arguments section SHALL have a `Copy parameters` button that copies the complete JSON input, including what line limits hide.

#### Scenario: Mixed arguments
- **GIVEN** a tool call with arguments `{"query": "foo", "limit": 5, "body": "line 1\nline 2", "filter": {"state": "open"}}`
- **WHEN** the user expands its card
- **THEN** it shows a row `Query` with `foo`, a row `Limit` with `5`, a row `Body` with a two-line code block, and a row `Filter` with coloured JSON
- **AND** no line of the arguments shows the JSON punctuation of the whole argument object

#### Scenario: No arguments
- **GIVEN** a tool call with arguments `{}`
- **WHEN** the user expands its card
- **THEN** no arguments section is shown

#### Scenario: Copy parameters
- **GIVEN** a tool call whose `body` argument has more lines than the density's limit
- **WHEN** the user clicks `Copy parameters` on its expanded card
- **THEN** the clipboard holds the indented JSON of all arguments, with every line of `body`

### Requirement: JSON results are coloured and structured
A JSON object or array result SHALL be shown indented with JSON syntax colours. An object whose values are all scalars SHALL be shown as labelled values instead, however many lines its indented form has. Any other result whose indented form exceeds 200 lines SHALL be shown as a collapsible tree whose top-level entries are visible and whose nested entries start collapsed. An object or array in the tree with more than 1,000 entries SHALL show its first 1,000 and then one non-expandable leaf naming how many more there are.

#### Scenario: Flat object as labelled values
- **GIVEN** a tool result `{"ok": true, "count": 3, "name": "build"}`
- **WHEN** its card is expanded
- **THEN** it shows the rows `Ok` `true`, `Count` `3` and `Name` `build`

#### Scenario: Nested JSON is coloured
- **GIVEN** a tool result `{"user": {"id": 1}, "tags": ["a"]}`
- **WHEN** its card is expanded
- **THEN** it is shown indented, with keys and string values in the theme's JSON colours

#### Scenario: Large JSON as a tree
- **GIVEN** a tool result that is an object with 50 keys, each holding an array of 10 objects
- **WHEN** its card is expanded
- **THEN** the 50 keys are listed and their arrays are collapsed
- **AND WHEN** the user expands one key
- **THEN** its 10 entries are shown

#### Scenario: Large flat object stays labelled values
- **GIVEN** a tool result that is an object of 300 string values
- **WHEN** its card is expanded
- **THEN** it shows 300 labelled rows, not a tree

#### Scenario: Long array in a tree
- **GIVEN** a tool result `{"items": [...]}` whose array holds 1,500 objects
- **WHEN** its card is expanded and the user expands `items`
- **THEN** its first 1,000 entries are shown, followed by a leaf `… 500 more` that does not expand

### Requirement: Patch results use the diff view
A result that is a unified or Git patch SHALL be shown with the app's diff view, per file, with syntax colours.

#### Scenario: git diff output
- **GIVEN** a tool result starting `diff --git a/src/a.rs b/src/a.rs` followed by one hunk
- **WHEN** its card is expanded
- **THEN** it is shown as a diff of `src/a.rs` with its added and removed lines

### Requirement: Search hits are grouped by file
Grep-style search output SHALL be shown grouped by file, each under a header with the workspace-relative path and its match count. Each line SHALL show its line number in a gutter. Matched lines SHALL be distinguished from context lines, and gaps between context groups SHALL be marked. The tool's summary line, including truncation, SHALL be shown under the hits.

#### Scenario: Two files with matches and context
- **GIVEN** a search_text result `src/a.rs\n10-fn f() {\n11:    foo();\n12-}\n\nsrc/b.rs\n3:foo\n(2 files, 2 matches)`
- **WHEN** its card is expanded
- **THEN** `src/a.rs` is shown with `1 match`, line 11 as a match and lines 10 and 12 as context, then `src/b.rs` with `1 match`
- **AND** `2 files, 2 matches` is shown under the hits

#### Scenario: Truncated search
- **GIVEN** a search result ending with `(40 files, 500 matches, truncated)`
- **WHEN** its card is expanded
- **THEN** the summary says the results were truncated

### Requirement: Search hits are coloured and the query is marked
Each hit line SHALL be syntax coloured by its file's language. When the search pattern is a literal string, every occurrence of it in matched lines SHALL be highlighted.

#### Scenario: Literal query highlighted
- **GIVEN** a search_text call with pattern `foo` and fixed strings, whose result has the matched line `11:    foo(); foo();`
- **WHEN** its card is expanded
- **THEN** both occurrences of `foo` on line 11 are highlighted

### Requirement: Path lists are shown as file lists
A result that is a list of paths, one per line, optionally followed by a count summary, SHALL be shown as a list with a file-type icon per entry, the directory part dimmed and the file name in full colour. Directory entries ending in `/` SHALL use a folder icon. The summary SHALL be shown under the list.

#### Scenario: glob result
- **GIVEN** a glob result `src/a.rs\nsrc/ui/b.rs\n(2 matches)`
- **WHEN** its card is expanded
- **THEN** it lists `a.rs` and `b.rs` with Rust file icons, their directories `src/` and `src/ui/` dimmed, and `2 matches` under the list

### Requirement: Shell header shows the outcome
A shell call's header SHALL show a running indicator while it runs. A completed call with a non-zero exit code SHALL show an `exit N` chip in the danger colour. A completed call with exit code 0 SHALL show no exit chip, except in developer mode, where it SHALL show a muted `exit 0` chip.

#### Scenario: Failed command
- **GIVEN** a shell call that completed with exit code 101
- **WHEN** the transcript shows it
- **THEN** its header shows `exit 101` in the danger colour

#### Scenario: Successful command
- **GIVEN** a shell call that completed with exit code 0, and developer mode off
- **WHEN** the transcript shows it
- **THEN** its header shows no exit chip

#### Scenario: Successful command in developer mode
- **GIVEN** a shell call that completed with exit code 0, and developer mode on
- **WHEN** the transcript shows it
- **THEN** its header shows `exit 0` in a muted chip

### Requirement: Collapsed failed shell call previews its error
A collapsed shell call that failed SHALL show the last non-empty line of its stderr under its header, in one truncated line. If stderr is empty, the last non-empty line of stdout SHALL be used.

#### Scenario: Failed build preview
- **GIVEN** a collapsed shell call that failed with stderr ending `error: could not compile querymt-gpui`
- **WHEN** the transcript shows it
- **THEN** `error: could not compile querymt-gpui` is shown under its header

### Requirement: Shell command is shown in full
An expanded shell card SHALL show the full command, wrapped, with shell syntax colours and a button that copies the command, also when the call failed before producing output. A call that passes an argument vector SHALL show and copy the program followed by each argument, quoted for the shell so argument boundaries survive; a shell script SHALL be shown and copied as sent. When the call's working directory differs from the session's, the card SHALL show it next to the command.

#### Scenario: Copy the command
- **GIVEN** an expanded shell card for `cargo test -p querymt-gpui`
- **WHEN** the user clicks the command's copy button
- **THEN** the clipboard holds `cargo test -p querymt-gpui`

#### Scenario: Copy an argument-vector command
- **GIVEN** an expanded shell card for command `echo` with arguments `hello world` and `it's`
- **WHEN** the user clicks the command's copy button
- **THEN** the clipboard holds `echo 'hello world' 'it'\''s'`

#### Scenario: Command of a call that failed to start
- **GIVEN** a shell call for `no-such-tool --help` whose result is a spawn error, not output
- **WHEN** its card is expanded
- **THEN** the command is shown with its copy button, above the error text

#### Scenario: Different working directory
- **GIVEN** a shell call with `workdir` `crates/querymt-gpui` in a session whose working directory is the repository root
- **WHEN** its card is expanded
- **THEN** the card shows `crates/querymt-gpui` beside the command

### Requirement: Shell output is shown from the end
When a shell call's output has more lines than the density's output line limit, the card SHALL show the last lines up to that limit, preceded by a control that names how many earlier lines are hidden. Clicking it SHALL show all lines.

#### Scenario: Long test output
- **GIVEN** a shell result whose stdout has 300 lines, with the density's limit at 80
- **WHEN** its card is expanded
- **THEN** lines 221 to 300 are shown under a control reading `220 earlier lines`
- **AND WHEN** the user clicks the control
- **THEN** all 300 lines are shown

### Requirement: Stderr is marked, not the whole output
A shell card SHALL show stdout followed by stderr. Stderr lines SHALL carry a tinted gutter mark, and stdout lines SHALL keep the normal text colour whether or not the call failed.

#### Scenario: Warnings on stderr of a successful command
- **GIVEN** a shell call with exit code 0, stdout `built`, and stderr `warning: unused variable`
- **WHEN** its card is expanded
- **THEN** `built` is shown in the normal text colour and `warning: unused variable` has the stderr gutter mark

#### Scenario: Failed command keeps stdout readable
- **GIVEN** a shell call with exit code 1, stdout `step 1 ok`, and stderr `step 2 failed`
- **WHEN** its card is expanded
- **THEN** `step 1 ok` is in the normal text colour and only `step 2 failed` has the stderr mark

### Requirement: Shell card footer
An expanded shell card with output SHALL end with a footer showing the stdout and stderr line counts, a toggle between wrapped and unwrapped lines, and a copy button. Copy SHALL put the full output on the clipboard as plain text without escape sequences: stdout, then stderr.

#### Scenario: Copy shell output
- **GIVEN** a shell call with stdout `a\nb` and stderr `c`
- **WHEN** the user clicks the footer's copy button
- **THEN** the clipboard holds `a\nb\nc`

### Requirement: Terminal sequences are rendered, not printed
In shell output and plain-text results, ANSI colour and style sequences SHALL be shown as the colours and styles they set, mapped to the theme's palette. A carriage return SHALL move to the start of the line: text printed after it SHALL replace only the characters in the columns it covers, and characters beyond it SHALL stay visible. A carriage return followed by a newline, or by nothing else on that line, SHALL leave the line as it was. Text cleared by an erase-line sequence SHALL NOT be shown. Other escape sequences SHALL NOT be shown.

#### Scenario: Coloured error word
- **GIVEN** shell output `\x1b[31merror\x1b[0m: failed`
- **WHEN** its card is expanded
- **THEN** `error` is drawn in the theme's red and `: failed` in the normal colour, and no escape characters are visible

#### Scenario: Progress line collapses
- **GIVEN** shell output `progress 10%\rprogress 50%\rprogress 100%\ndone`
- **WHEN** its card is expanded
- **THEN** it shows the two lines `progress 100%` and `done`

#### Scenario: Shorter text overwrites only its columns
- **GIVEN** shell output `downloading 100%\rdone`
- **WHEN** its card is expanded
- **THEN** it shows `doneloading 100%`

#### Scenario: Carriage return before a newline
- **GIVEN** shell output `line one\r\nline two`
- **WHEN** its card is expanded
- **THEN** it shows the two lines `line one` and `line two`

#### Scenario: Cursor sequences are dropped
- **GIVEN** shell output `\x1b[?25lworking\x1b[?25h`
- **WHEN** its card is expanded
- **THEN** it shows `working`

### Requirement: Failed calls lead with the error
An expanded card of a failed tool call without a dedicated view SHALL show the error first, in an error block, followed by the call's arguments.

#### Scenario: Failed MCP call
- **GIVEN** an MCP tool call that failed with the error `rate limited` and arguments `{"repo": "x"}`
- **WHEN** its card is expanded
- **THEN** `rate limited` is shown in an error block above the `Repo` `x` argument row

### Requirement: Result views are prepared once per result
The view of a tool call's arguments and result SHALL be derived when the call's content changes, and SHALL NOT be derived again while the transcript renders, scrolls or animates.

#### Scenario: Scrolling past a large search result
- **GIVEN** an expanded search card with 500 hits
- **WHEN** the user scrolls the transcript past it and back
- **THEN** the search output is parsed once

### Requirement: The web build presents results the same way
The web build SHALL present tool arguments and results with the same views as the desktop build.

#### Scenario: Search card in the web build
- **GIVEN** the web build showing a session with a search_text call
- **WHEN** the user expands its card
- **THEN** the hits are grouped by file as on desktop
