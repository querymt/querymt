# command-palette Specification

## Purpose

Defines how the main window's palette opens, which scope its search shows (sessions, commands or slash commands), and how the session scope lists, orders and searches sessions, so switching sessions and running commands never compete for the same search.

## Requirements

### Requirement: Two shortcuts open the palette
In the main window, Cmd+P on macOS and Ctrl+P elsewhere SHALL open the palette in the session scope, with an empty search. Cmd+Shift+P on macOS and Ctrl+Shift+P elsewhere SHALL open it in the command scope, with `>` in the search and the cursor after it. A shortcut pressed while the palette shows its scope SHALL close the palette and return the keyboard to where it was. Pressed while another scope shows, it SHALL switch to its scope and clear the rest of the search.

#### Scenario: Open the session scope
- **WHEN** the user presses Cmd+P with the palette closed
- **THEN** the palette opens with an empty search and lists sessions

#### Scenario: Open the command scope
- **WHEN** the user presses Cmd+Shift+P with the palette closed
- **THEN** the palette opens with `>` in the search, the cursor after it, and lists Actions and Go to

#### Scenario: Same shortcut closes the palette
- **GIVEN** the palette was opened with Cmd+Shift+P from the session composer
- **WHEN** the user presses Cmd+Shift+P again
- **THEN** the palette closes and the composer has the keyboard

#### Scenario: Other shortcut switches the scope
- **GIVEN** the palette shows the command scope with `>side` typed
- **WHEN** the user presses Cmd+P
- **THEN** the palette stays open, the search is empty and sessions are listed

#### Scenario: Shortcut closes the theme list
- **GIVEN** the palette shows the theme list
- **WHEN** the user presses Cmd+P or Cmd+Shift+P
- **THEN** the palette closes and the theme in use before the list opened is shown

### Requirement: The search's prefix sets the scope
The first character of the search SHALL set the scope: none, the session scope; `>`, the command scope; `/`, or `>` followed by `/`, the slash command scope. Spaces before a prefix and between `>` and `/` SHALL be ignored. The prefix SHALL NOT be part of the text matched. Editing the search SHALL change the scope at once, with the highlight on the first row of the new list unless the session scope's own rule applies.

#### Scenario: Typing the command prefix
- **GIVEN** the palette was opened with Cmd+P
- **WHEN** the user types `>`
- **THEN** Actions and Go to are listed and no session is

#### Scenario: Deleting the prefix returns to sessions
- **GIVEN** the palette was opened with Cmd+Shift+P
- **WHEN** the user deletes the `>`
- **THEN** sessions are listed

#### Scenario: Slash after the command prefix
- **GIVEN** a session that advertises `compact` is open
- **WHEN** the user types `> /comp`
- **THEN** only slash commands are listed and `compact` is the first row

#### Scenario: The prefix is not matched
- **GIVEN** a session titled "A > B comparison" exists
- **WHEN** the user types `>sidebar`
- **THEN** "Toggle sidebar" is the first row and the session is not listed

### Requirement: The session scope lists sessions only
The session scope SHALL list the top-level sessions of every connected agent, resolved and archived ones included, and no action, page or slash command. A mesh peer's sessions SHALL be listed only when the app is set to list that peer's sessions. Each row SHALL show the session's title and, under it, its workspace, with the agent's name when more than one agent is connected. A resolved or archived session SHALL carry the word "Resolved" or "Archived" at the end of its row.

#### Scenario: Sessions only
- **GIVEN** a session that advertises `compact` is open
- **WHEN** the user presses Cmd+P
- **THEN** every row is a session, and neither "New session" nor `compact` is listed

#### Scenario: Session outside the sidebar is listed
- **GIVEN** a top-level session that the sidebar does not show
- **WHEN** the user presses Cmd+P and types part of its title
- **THEN** the session is listed

#### Scenario: Archived session is marked
- **GIVEN** an archived session titled "Old spike"
- **WHEN** the user presses Cmd+P and types `spike`
- **THEN** its row ends with "Archived"

#### Scenario: Agent named with two agents
- **GIVEN** two connected agents, each with a session in the workspace `querymt`
- **WHEN** the user presses Cmd+P
- **THEN** each of those rows shows `querymt` and its agent's name under the title

### Requirement: Order of the session scope
With no search, the 100 sessions the main window showed most recently since the app started SHALL come first, ordered by when it last showed them, most recent first. The other sessions (never shown since the app started, or shown before those 100) SHALL follow, in the order of the app's recently opened sessions and then by last update, newest first, with open sessions before resolved and archived ones. At most 50 rows SHALL be shown; a search SHALL still find the sessions beyond them.

#### Scenario: Most recently shown first
- **GIVEN** the main window showed session A, then B, then A again
- **WHEN** the user presses Cmd+P
- **THEN** the first two rows are A and B, in that order

#### Scenario: Order after a restart
- **GIVEN** the app was restarted and no session has been shown since
- **WHEN** the user presses Cmd+P
- **THEN** the sessions on the app's list of recently opened sessions come first, in that list's order, before the others

#### Scenario: More sessions than rows
- **GIVEN** 80 top-level sessions
- **WHEN** the user presses Cmd+P
- **THEN** 50 rows are listed, and typing the title of the oldest session lists it

### Requirement: The highlight starts on the previous session
When the session scope has no search, the highlight SHALL start on the first row that is not the session the main window shows. When that session is the only row, the highlight SHALL be on it. With a search, the highlight SHALL start on the first row.

#### Scenario: Return to the previous session
- **GIVEN** the main window showed session A and now shows B
- **WHEN** the user presses Cmd+P and then Enter
- **THEN** the main window shows A

#### Scenario: No session shown
- **GIVEN** the Start page is shown and B was the last session shown
- **WHEN** the user presses Cmd+P
- **THEN** the highlight is on the first row, B

#### Scenario: Only the shown session
- **GIVEN** one session exists and the main window shows it
- **WHEN** the user presses Cmd+P
- **THEN** the highlight is on that session's row

### Requirement: Searching sessions
A search in the session scope SHALL follow the app's search rules (picker-search). It SHALL match a session's title and, ranked below a title match, its workspace's name and its agent's name. Sessions that match equally well SHALL keep the order they have without a search. When nothing matches, the palette SHALL say that no session matches and that `>` searches commands.

#### Scenario: Title before workspace
- **GIVEN** a session titled "Fix the mesh relay" in the workspace `website`, and a session titled "Landing page" in the workspace `mesh`
- **WHEN** the user presses Cmd+P and types `mesh`
- **THEN** "Fix the mesh relay" is listed before "Landing page"

#### Scenario: Equal matches keep the recent order
- **GIVEN** sessions "Review A" and "Review B", of which "Review B" was shown last
- **WHEN** the user presses Cmd+P and types `review`
- **THEN** "Review B" is listed before "Review A"

#### Scenario: No session matches
- **WHEN** the user presses Cmd+P and types text that no session matches
- **THEN** no row is listed, and the palette says that no session matches and that `>` searches commands

### Requirement: Picking a session
Picking a session row with Enter or a click SHALL close the palette and show that session in the main window, as picking it in the sidebar does. Tab on a session row SHALL do nothing and SHALL leave the keyboard in the search field.

#### Scenario: Pick a session with Enter
- **GIVEN** the Sessions page is shown and the highlight is on session A's row
- **WHEN** the user presses Enter
- **THEN** the palette closes and the main window shows session A

#### Scenario: Tab on a session row
- **GIVEN** the highlight is on a session row
- **WHEN** the user presses Tab
- **THEN** the palette stays open with the same row highlighted and the search field focused

### Requirement: The command scope lists no sessions
The command scope SHALL list the Actions group, the open session's Slash commands group and the Go to group, with the rows and the behaviour the slash-commands capability defines for the command palette. It SHALL NOT list sessions, whatever their titles.

#### Scenario: A session title does not hide a command
- **GIVEN** an open session that advertises `worktree` with the subcommand `create`, and another session titled "create worktree for the parser"
- **WHEN** the user presses Cmd+Shift+P and types `worktree create`
- **THEN** `worktree create…` is the first row and no session is listed

#### Scenario: Command scope with no search
- **GIVEN** an open session that advertises `compact`
- **WHEN** the user presses Cmd+Shift+P
- **THEN** the groups are Actions, Slash commands and Go to, in that order

### Requirement: The slash command scope lists slash commands only
The slash command scope SHALL list only the open session's slash commands and their subcommands, with the rows, order, marks, unavailable reasons and keys they have in the command scope. With no session open, it SHALL list nothing and say that slash commands need an open session. With a session that advertises none, it SHALL list nothing and say that the session has no commands.

#### Scenario: Slash scope lists commands only
- **GIVEN** an open session that advertises `compact`
- **WHEN** the user presses Cmd+P and types `/`
- **THEN** `compact` is listed, and neither the action "New session" nor the page "Agents" nor any session is

#### Scenario: Subcommand found by its words
- **GIVEN** an open session that advertises `worktree` with the subcommand `create`
- **WHEN** the user presses Cmd+P, types `/worktree cre` and presses Enter
- **THEN** the palette closes and the composer contains `/worktree create `, focused with the cursor at the end

#### Scenario: Slash scope without a session
- **GIVEN** the Start page is shown
- **WHEN** the user presses Cmd+P and types `/`
- **THEN** no row is listed and the palette says that slash commands need an open session

#### Scenario: Slash scope with a session without commands
- **GIVEN** an open session whose agent advertises no command
- **WHEN** the user presses Cmd+P and types `/`
- **THEN** no row is listed and the palette says that the session has no commands

### Requirement: The palette names its prefixes
The search field's placeholder SHALL name what the current scope searches. While the session scope has an empty search, the palette SHALL show a line under the list naming `>` for commands and `/` for slash commands. The line that says Enter runs a command and Tab adds arguments (slash-commands) SHALL take that line's place while it applies.

#### Scenario: Hint in the session scope
- **WHEN** the user presses Cmd+P
- **THEN** the placeholder reads "Search sessions…" and the line under the list names `>` for commands and `/` for slash commands

#### Scenario: Hint line follows the scope
- **GIVEN** the palette shows the session scope with an empty search
- **WHEN** the user types `>`
- **THEN** the hint line is gone, and after the `>` is deleted it is shown again with the placeholder "Search sessions…"
