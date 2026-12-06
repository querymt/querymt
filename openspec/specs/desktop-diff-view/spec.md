# desktop-diff-view Specification

## Purpose

Shows the file changes an agent made in QueryMT Desktop (desktop and web builds), both in the turn changes panel and in edit cards in the transcript. Diffs stay readable with syntax colours and word emphasis, and stay responsive however large the change is.

## Requirements

### Requirement: Turn changes panel lists each changed file
The turn changes panel SHALL list every file the turn changed, in the order the turn first touched them, each under a header with its workspace-relative path and its added and removed line counts. The panel header SHALL show the number of files and the turn's total added and removed lines. A turn whose saved tool calls hold no displayable change SHALL show the existing "Diff preview unavailable" note.

#### Scenario: Turn that changed two files
- **GIVEN** a turn whose tool calls edited `src/a.rs` (2 added, 1 removed) and then created `src/b.rs` (5 added)
- **WHEN** the user opens the turn's changes
- **THEN** the panel header shows `2 files`, `+7` and `-1`
- **AND** the panel lists `src/a.rs` with `+2 -1` before `src/b.rs` with `+5 -0`

#### Scenario: Turn without displayable changes
- **GIVEN** a turn whose edit tool calls were loaded without their arguments or diffs
- **WHEN** the user opens the turn's changes
- **THEN** the panel shows the note that a diff preview is unavailable and lists no file

### Requirement: Files fold from their header
Clicking a file header SHALL collapse or expand that file. A panel with more than one file SHALL offer a control that collapses all files, or expands all files once any is collapsed. Opening another turn's changes SHALL show every file expanded and scroll to the top.

#### Scenario: Collapse one file
- **GIVEN** the panel shows two expanded files
- **WHEN** the user clicks the first file's header
- **THEN** the first file's lines are hidden, its header stays, and the second file is unchanged

#### Scenario: Collapse all files
- **GIVEN** the panel shows three expanded files
- **WHEN** the user clicks the collapse-all control
- **THEN** only the three file headers are shown

### Requirement: File header stays pinned while its file scrolls
While the lines of a file are scrolled past the top of the panel, that file's header SHALL stay visible at the top of the panel until the next file's header reaches it.

#### Scenario: Scrolling through a long file
- **GIVEN** the panel shows a file with 300 changed lines followed by a second file
- **WHEN** the user scrolls so the first file's line 150 is at the top
- **THEN** the first file's header is visible at the top of the panel

### Requirement: Unified or split layout
The panel header SHALL offer a choice between a unified layout (removed lines before added lines in one column) and a split layout (old and new side by side). The choice SHALL apply to every diff in the app, except that edit cards in the compact density (the quick panel, where a split view is unreadable) SHALL always use the unified layout. The choice SHALL be remembered across restarts. With no remembered choice the layout SHALL be unified.

#### Scenario: Switch to split
- **GIVEN** the panel shows a file in the unified layout
- **WHEN** the user chooses the split layout
- **THEN** the old lines are shown in the left column and the new lines in the right column, with matching unchanged lines on the same row

#### Scenario: Layout survives a restart
- **GIVEN** the user chose the split layout
- **WHEN** the app is restarted and a turn's changes are opened
- **THEN** the panel uses the split layout

#### Scenario: Compact density stays unified
- **GIVEN** the user chose the split layout
- **WHEN** an edit card is expanded in the compact density
- **THEN** the card shows the unified layout

#### Scenario: First start uses unified
- **GIVEN** no layout was ever chosen
- **WHEN** a turn's changes are opened
- **THEN** the panel uses the unified layout

### Requirement: Diff lines are syntax coloured
Diff lines SHALL be coloured by the language of the file's path, with the same colours the app uses for code blocks of that language in the current theme. A file whose language is unknown SHALL be shown without syntax colours. Changing the theme SHALL recolour open diffs.

#### Scenario: Rust file is coloured
- **GIVEN** a turn changed `src/lib.rs` by adding the line `fn main() {}`
- **WHEN** its changes are shown
- **THEN** `fn` is drawn in the theme's keyword colour, the same colour as in a `rust` code block

#### Scenario: Unknown language is plain
- **GIVEN** a turn changed `notes.unknownext`
- **WHEN** its changes are shown
- **THEN** its lines are drawn in the plain text colour with the add and remove tints only

#### Scenario: Theme change recolours
- **GIVEN** the panel shows a coloured Rust diff
- **WHEN** the user switches from a dark to a light theme
- **THEN** the diff's keywords use the light theme's keyword colour

### Requirement: Changed words are emphasised
When a removed line is paired with an added line, the parts that differ SHALL be emphasised within the line, on top of the line's add or remove tint.

#### Scenario: One word renamed
- **GIVEN** a change replaced `let total = 1;` with `let count = 1;`
- **WHEN** the change is shown
- **THEN** only `total` is emphasised on the removed line and only `count` on the added line

### Requirement: Line numbers follow the file
Each diff line SHALL show its line number in the file when the change's position is known. A change whose position is not known SHALL be numbered from 1 and its hunk SHALL be marked as unanchored rather than show a made-up position.

#### Scenario: Anchored edit
- **GIVEN** an edit whose receipt places its hunk at old line 40 and new line 40
- **WHEN** the change is shown
- **THEN** its first line is numbered 40

#### Scenario: Unanchored edit
- **GIVEN** an edit built from its arguments without a receipt position
- **WHEN** the change is shown
- **THEN** its lines are numbered from 1 and its hunk is marked as unanchored

### Requirement: Unchanged context folds
In a change made of whole-file text, runs of unchanged lines longer than the context around the changes SHALL be folded to a row that says how many lines it hides. Clicking that row SHALL show the hidden lines. The text of an edit (a snippet) SHALL show every line, none folded.

#### Scenario: Unchanged middle of a file
- **GIVEN** a whole-file change that edits line 10 and line 200 of a 250-line file
- **WHEN** the change is shown
- **THEN** lines between the two edits' context are folded into one row naming the hidden line count
- **AND WHEN** the user clicks that row
- **THEN** the hidden lines are shown

### Requirement: Successive edits of one file show as one diff when composable
When every edit a turn made to a file can be applied in order to that file's text as it was before the turn, the panel SHALL show one diff from the text before the turn to the text after it. Otherwise it SHALL show each edit as its own section labelled `Change i of N`, in order, counting edits (not tool calls). An edit that hits more than one place in the file, such as a replace-all, cannot be applied as one change and is shown as its own section. Paths that name the same file inside the workspace are one file.

#### Scenario: Two edits on a known file
- **GIVEN** a turn whose first change to `src/a.rs` carries the whole old and new file text, followed by an edit replacing one line that occurs once in the new text
- **WHEN** the turn's changes are shown
- **THEN** `src/a.rs` shows one diff containing both changes and no `Change i of N` labels

#### Scenario: Edits without a known base
- **GIVEN** a turn with two snippet edits of `src/a.rs` and no whole-file text for it
- **WHEN** the turn's changes are shown
- **THEN** `src/a.rs` shows `Change 1 of 2` and `Change 2 of 2`, each with its own edit

### Requirement: Diff panel stays responsive on large changes
Showing or scrolling a diff SHALL lay out only the lines near the visible area, and SHALL NOT recompute diffs that did not change. Syntax colours and word emphasis SHALL be prepared without blocking the window, and SHALL be skipped for files or lines above the app's size limits. Lines SHALL be shown, uncoloured, until colours are ready.

#### Scenario: Turn that wrote a large file
- **GIVEN** a turn that created a file with 20000 lines
- **WHEN** the user opens the turn's changes and scrolls to the end
- **THEN** the panel shows the first lines at once, and the number of laid-out line rows never exceeds what fits in the panel plus a fixed margin

#### Scenario: Scrolling does not recompute diffs
- **GIVEN** the panel shows a turn's changes
- **WHEN** the user scrolls the panel
- **THEN** no file's diff is computed again

#### Scenario: Colours arrive after the lines
- **GIVEN** a diff whose colours are still being prepared
- **WHEN** it is shown
- **THEN** its lines are readable without colours and gain colours once prepared, without the scroll position moving

### Requirement: Diff lines can be selected and copied
The user SHALL be able to select diff lines and copy them. The copied text SHALL be the lines' code without line numbers or change signs.

#### Scenario: Copy two added lines
- **GIVEN** a diff with the added lines `a = 1` and `b = 2`
- **WHEN** the user selects both lines and copies
- **THEN** the clipboard holds `a = 1\nb = 2`

### Requirement: Edit cards use the same diff view
An edit tool call's card in the transcript SHALL show its change with the same syntax colours, word emphasis, line numbering and layout as the turn changes panel. The card SHALL be as tall as its diff, up to its current maximum height, and scroll inside that height when the diff is taller. A card that edits more than one file SHALL show each file under its own header.

#### Scenario: Edit card is coloured
- **GIVEN** an `edit` call that changed one line of `src/lib.rs`
- **WHEN** the user expands its card
- **THEN** the change is shown with Rust syntax colours and the changed words emphasised

#### Scenario: Multi-file edit card
- **GIVEN** a `multiedit` call that changed `src/a.rs` and `src/b.rs`
- **WHEN** the user expands its card
- **THEN** the card shows a header for each file with its own diff below it

#### Scenario: Short edit card fits its diff
- **GIVEN** an `edit` call that changed one line of a three-line file
- **WHEN** the user expands its card
- **THEN** the card ends at the diff's last line, with no empty space under it

#### Scenario: Long edit card scrolls in the diff block
- **GIVEN** an `edit` call that changed 200 lines
- **WHEN** the user expands its card
- **THEN** the card is as tall as the diff block and its lines scroll inside it

#### Scenario: Wide edit card keeps its last line clear of the scrollbar
- **GIVEN** an `edit` call whose changed line is wider than the card
- **WHEN** the user expands its card
- **THEN** the horizontal scrollbar lies below the diff's last line, not over it

### Requirement: The web build has the same diff view
The web build SHALL show diffs with the same layout, colours, folding and size limits as the desktop build.

#### Scenario: Diff panel in the web build
- **GIVEN** the web build connected to an agent
- **WHEN** the user opens a turn's changes
- **THEN** the panel shows coloured diffs with pinned file headers, as on desktop
