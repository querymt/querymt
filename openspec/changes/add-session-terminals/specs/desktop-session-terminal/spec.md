# Spec Delta

## Purpose

Gives QueryMT Desktop, native and web, a basic integrated terminal for the open session, like the terminal panel of an editor, that runs on the node hosting the session.

## ADDED Requirements

### Requirement: Terminal panel on the session page
When the agent advertises `session_terminals_version: 1`, the session page SHALL offer a terminal panel below the transcript. Ctrl+\` on every platform, a toolbar button and the command palette entry "Toggle terminal" SHALL show and hide it. Showing the panel for a session with no terminal SHALL open one. Hiding the panel SHALL NOT close or detach terminals. When the agent does not advertise terminals, the button, palette entry and shortcut SHALL be absent or do nothing.

#### Scenario: First toggle opens a terminal
- **WHEN** a session with no terminals is shown and the user presses Ctrl+\`
- **THEN** the panel appears with one terminal tab, focused, showing the shell prompt

#### Scenario: Hiding the panel keeps the terminal running
- **WHEN** a command is running in the terminal and the user presses Ctrl+\` to hide the panel and again to show it
- **THEN** the command is still running and its output produced in between is on screen

#### Scenario: Agent without terminal support
- **WHEN** the connected agent does not advertise `session_terminals_version`
- **THEN** the session page has no terminal button and Ctrl+\` does nothing

### Requirement: One tab per terminal of the shown session
The panel SHALL show one tab per terminal of the shown session, in opening order, with the terminal's title, and a button to open another terminal. When the session's terminal limit is reached, that button SHALL be disabled with the reason. Closing a tab SHALL close its terminal.

#### Scenario: Second terminal tab
- **WHEN** a session has one terminal and the user clicks the open-terminal button
- **THEN** a second tab opens with its own shell, and the first terminal is unaffected

#### Scenario: Limit reached disables opening
- **WHEN** the shown session has as many running terminals as the host allows per session
- **THEN** the open-terminal button is disabled and its tooltip states the limit

### Requirement: The panel follows the shown session
Switching to another session SHALL show that session's terminals. Returning to a session SHALL show its terminals with their current screens. Terminals opened by other clients for the same session SHALL appear when `querymt/terminal/changed` arrives.

#### Scenario: Switching sessions switches terminals
- **WHEN** session S1 has a terminal running `htop` and the user switches to session S2 and back
- **THEN** S2 shows its own terminals or none, and on return S1 shows `htop`'s current screen

#### Scenario: Terminal opened elsewhere appears
- **WHEN** `qmacp` opens a terminal for the session shown in Desktop
- **THEN** a new tab for it appears in Desktop's panel without user action

### Requirement: The panel shows where a terminal runs
Each terminal tab SHALL show the node its shell runs on. A terminal on the node Desktop is connected to SHALL say `local`. A terminal on a mesh peer SHALL show the peer's label and be visually marked as remote.

#### Scenario: Remote session terminal names its node
- **WHEN** the user opens a terminal for a session hosted by mesh peer `dev-gpu`
- **THEN** the tab shows `dev-gpu` and the remote marker

### Requirement: Basic terminal emulation
The terminal SHALL render:
- 16-colour, 256-colour and true colour text;
- bold, italic, underline and inverse;
- a blinking-free cursor;
- the alternate screen used by full-screen programs.

It SHALL use the code font and code size from Appearance, and the theme's terminal ANSI colours or a built-in palette when the theme has none. Its scrollback SHALL be scrollable with the mouse wheel and keyboard. Window titles set by programs SHALL become the tab title.

#### Scenario: Full-screen program renders
- **WHEN** the user runs `vim` in the terminal and quits it
- **THEN** vim draws on the alternate screen, and after quitting the earlier shell output is shown again

#### Scenario: Colours follow the theme
- **WHEN** the user runs `ls --color` and then switches to another theme
- **THEN** the coloured file names are repainted with the new theme's ANSI colours without new output

#### Scenario: Scroll back through earlier output
- **WHEN** the user runs `seq 1 500` and scrolls the terminal up with the mouse wheel
- **THEN** earlier numbers become visible, and new output returns the view to the bottom

### Requirement: Keyboard input goes to the shell
While a terminal has focus, typed keys SHALL be sent to the shell as xterm byte sequences, honouring application cursor and keypad modes. Ctrl+letter on Linux and Windows SHALL go to the shell. App shortcuts that use those keys SHALL NOT fire while the terminal has focus. Ctrl+\` and copy and paste (Cmd+C and Cmd+V on macOS, Ctrl+Shift+C and Ctrl+Shift+V elsewhere) SHALL remain with the app. On macOS, other Cmd shortcuts SHALL remain with the app.

#### Scenario: Ctrl+C interrupts the running program
- **WHEN** `sleep 100` runs in a focused terminal and the user presses Ctrl+C
- **THEN** `sleep` is interrupted and the prompt returns

#### Scenario: Ctrl+F reaches the shell on Linux
- **WHEN** the terminal has focus on Linux and the user presses Ctrl+F
- **THEN** the shell receives Ctrl+F and the session find bar does not open

#### Scenario: Toggle shortcut works from the terminal
- **WHEN** the terminal has focus and the user presses Ctrl+\`
- **THEN** the panel hides and focus returns to the composer

### Requirement: Copy and paste
Selecting text with the mouse SHALL highlight it, and the copy shortcut SHALL copy it as plain text. The paste shortcut SHALL send clipboard text to the shell. When the program enabled bracketed paste, the text SHALL be wrapped in bracketed-paste markers.

#### Scenario: Copy a selection
- **WHEN** the user selects the output line `hello` and presses the copy shortcut
- **THEN** the clipboard contains `hello` without escape sequences

#### Scenario: Bracketed paste into a shell that requests it
- **WHEN** the shell has enabled bracketed paste and the user pastes two lines
- **THEN** the shell receives both lines inside bracketed-paste markers and does not run them on paste

### Requirement: The terminal follows the panel size
The terminal's columns and rows SHALL follow the panel's size and the code font, and SHALL be sent to the host when they change, debounced while dragging.

#### Scenario: Resizing the panel resizes the shell
- **WHEN** the user drags the panel taller and wider while `top` runs
- **THEN** `top` redraws to the new size once the drag ends

### Requirement: Exited terminals and open errors are shown
An exited terminal SHALL stay in its tab with its final screen and a line stating the exit code or signal and reason. It SHALL offer to close the tab or open a new terminal. A failed open SHALL show the error in the panel in words, for example "No Shell access on dev-gpu" or "This session has no workspace".

#### Scenario: Exited terminal shows its status
- **WHEN** the user types `exit 2` in a terminal
- **THEN** the tab keeps the final screen and shows that the shell exited with code 2

#### Scenario: Access denied on a remote host
- **WHEN** the user opens a terminal for a session on a peer that has not granted Shell to this node
- **THEN** the panel shows that this node has no Shell access on that peer, and no tab with a shell is created

### Requirement: Reconnection reattaches terminals
After the agent connection is restored, every terminal shown before the disconnect SHALL be reattached from its last offset without user action.

#### Scenario: Agent reconnect reattaches terminals
- **WHEN** the WebSocket connection to the agent drops and reconnects while a terminal is shown
- **THEN** the terminal is reattached, output produced during the outage appears, and typing works again

### Requirement: The web build has the same terminal
The web build SHALL offer the same panel and behaviour over its WebSocket connection. The shell SHALL run on the session's host, never in the browser.

#### Scenario: Terminal in the web build
- **WHEN** a user opens the web build served by `qmtcode --dashboard` and toggles the terminal on a session
- **THEN** a shell opens in the session's workspace on that `qmtcode` host and accepts input
