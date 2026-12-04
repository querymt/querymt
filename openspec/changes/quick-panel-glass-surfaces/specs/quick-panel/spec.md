# Spec Delta

## ADDED Requirements

### Requirement: Expanded tool details are one see-through layer
Over a material, an expanded tool call's details SHALL darken or lighten the material once, by the amount of a single panel surface, however many parts (header, command line, output, scrolling area, code) they hold. The material SHALL stay visible through the details as it does through the rest of the conversation.

#### Scenario: Expanded shell output over glass
- **GIVEN** the panel is over a material and shows a finished shell tool call
- **WHEN** the user expands it
- **THEN** the command line and its output are drawn on one translucent surface, no darker than any other surface of the conversation, and the material shows through it

#### Scenario: Expanded file read and fetch over glass
- **GIVEN** the panel is over a material
- **WHEN** the user expands a file read or a web fetch
- **THEN** its content is drawn on one translucent surface, the same as an expanded shell call's

#### Scenario: Expanded edit over glass
- **GIVEN** the panel is over a material
- **WHEN** the user expands an edit with a diff
- **THEN** the diff's added and removed lines keep their tints, and everything else in it lies on one translucent surface

#### Scenario: Expanded tool details without a material
- **GIVEN** the panel or the main window has no material
- **WHEN** the user expands a tool call
- **THEN** its details look as they did before this change

### Requirement: The activity row floats like the composer
Over a material, the activity bar, the waiting-messages bubble and the scroll-to-latest button above the composer SHALL be drawn as faint pills like the composer, see-through to the material, with no shadow or glow. Their text SHALL keep its contrast over the worst backdrop the panel is held to.

#### Scenario: Running tool over glass
- **GIVEN** the panel is over a material and a tool is running in its conversation
- **THEN** the activity bar naming the tool is a faint see-through pill like the composer under it, not an opaque box

#### Scenario: Waiting messages and scroll button over glass
- **GIVEN** the panel is over a material, messages are waiting and the conversation is scrolled up
- **THEN** the waiting-messages bubble and the scroll-to-latest button have the same faint see-through look as the activity bar

#### Scenario: Activity text over a white window
- **GIVEN** the panel is over a material and a white window lies behind it
- **WHEN** a tool is running
- **THEN** the activity bar's text keeps a contrast of at least 4.5:1 against what is drawn behind it

#### Scenario: Activity row without a material
- **GIVEN** the panel or the main window has no material
- **THEN** the activity bar, the waiting-messages bubble and the scroll-to-latest button look as they did before this change

### Requirement: Floating panels in a conversation are see-through
Over a material, the boxes that float over or replace part of the conversation (the waiting-messages list, the notice about MCP servers, the bar shown instead of a read-only session's composer, and a table's copy button) SHALL be drawn see-through to the material, as the panel's other overlays are, and SHALL cast no shadow on it.

#### Scenario: Waiting-messages list over glass
- **GIVEN** the panel is over a material and messages are waiting
- **WHEN** the user opens the waiting-messages list
- **THEN** it is a translucent box with no shadow, and the material shows through it

#### Scenario: Read-only session over glass
- **GIVEN** the panel is over a material
- **WHEN** it shows a session that takes no input
- **THEN** the bar explaining why is translucent and casts no shadow

#### Scenario: MCP notice and table copy button over glass
- **GIVEN** the panel is over a material
- **WHEN** an MCP notice is shown above the composer, or the pointer is over a markdown table
- **THEN** the notice and the table's copy button are translucent and cast no shadow

#### Scenario: Floating panels without a material
- **GIVEN** the panel or the main window has no material
- **THEN** these boxes keep their opaque fill and shadow

### Requirement: Request cards do not stack fills
Over a material, a permission request's command summary SHALL be drawn with a single faint fill inside its card, not as a separately darkened box with its own border.

#### Scenario: Permission request over glass
- **GIVEN** the panel is over a material
- **WHEN** a permission request with a command summary is shown
- **THEN** the summary lies on one faint fill inside the card and the material still shows through it

## MODIFIED Requirements

### Requirement: Pick a session
The panel SHALL let the user switch to any existing session by searching sessions by title, workspace or agent, with sessions that wait for the user or are running listed first. Switching SHALL change only the panel. In the list, Up and Down SHALL move over the rows and Enter SHALL show the marked row. Cmd/Ctrl+1 to 8 SHALL show that row of the session list, which carries its shortcut as a hint, wherever the keyboard is in the panel: in a conversation, in a new quick chat's bar, in the session list, in the model picker and in the folder chooser. With the list closed, the rows SHALL be counted as the list shows them when it opens, which is unfiltered: closing the list SHALL clear its search. Showing a session SHALL close any open sheet and put the keyboard on the composer when it is shown, and on the panel otherwise. The model picker SHALL be navigable the same way (Up, Down, Enter).

#### Scenario: React to a running session
- **GIVEN** session A is running in the background and is not shown in the main window
- **WHEN** the user picks session A in the panel
- **THEN** the panel shows session A's conversation with its live reply, and the main window is unchanged

#### Scenario: Switch by number from a conversation
- **GIVEN** the panel shows session A, the session list is closed, and session B is the second row of the session list
- **WHEN** the user presses Cmd/Ctrl+2
- **THEN** the panel shows session B with its composer focused, no sheet is open, and the main window is unchanged

#### Scenario: Switch by number from a new quick chat
- **GIVEN** the panel shows an empty quick chat bar
- **WHEN** the user presses Cmd/Ctrl+1
- **THEN** the panel shows the first session of the session list

#### Scenario: Switch by number over a picker
- **GIVEN** the model picker or the folder chooser is open
- **WHEN** the user presses Cmd/Ctrl+1
- **THEN** the picker closes without changing the panel's model or folder, and the panel shows the first session of the session list

#### Scenario: The list opens unfiltered
- **GIVEN** the user typed in the session list's search and closed the list
- **WHEN** the user opens the list again
- **THEN** its search is empty, and each row's hint is the key that shows that row with the list closed

#### Scenario: No session at that number
- **GIVEN** the session list holds two sessions
- **WHEN** the user presses Cmd/Ctrl+5, with the list open or closed
- **THEN** the panel shows what it showed before and any open sheet stays open

### Requirement: Session list by keyboard
Cmd+P on macOS and Ctrl+P elsewhere, the key of the main window's session switcher, SHALL open the panel's session list with its search focused, and SHALL close it again, returning the focus to the composer. It SHALL work both in a new quick chat's bar and in a conversation. Cmd/Ctrl+K SHALL NOT open or close anything in the panel.

#### Scenario: Open the session list
- **GIVEN** the panel shows a conversation and the composer has focus
- **WHEN** the user presses Cmd/Ctrl+P
- **THEN** the session list opens with its search focused

#### Scenario: Close it again
- **GIVEN** the session list is open
- **WHEN** the user presses Cmd/Ctrl+P
- **THEN** the list closes and the keyboard is on the composer when it is shown, and on the panel otherwise (a read-only conversation), so Esc and the shortcuts keep working

#### Scenario: Cmd/Ctrl+K is free
- **GIVEN** the panel shows a conversation, with the session list open or closed
- **WHEN** the user presses Cmd/Ctrl+K
- **THEN** the list stays as it was and no other sheet opens

### Requirement: Model picker by keyboard
Cmd+M on macOS and Ctrl+M elsewhere SHALL open the model picker, and SHALL close it again when it is open, as Cmd/Ctrl+P does for the session list.

#### Scenario: Cmd+M twice
- **GIVEN** the model picker is open
- **WHEN** the user presses Cmd/Ctrl+M
- **THEN** the picker closes and the keyboard is on the composer when it is shown, and on the panel otherwise (a read-only conversation), so Esc and the shortcuts keep working

### Requirement: One sheet at a time, and the keyboard never lost
The session list, the model picker and the folder chooser SHALL take the conversation's place one at a time: opening one SHALL close any other and move the keyboard to the one opened. In any order of these keys, Esc SHALL close the open sheet and then the panel, and the panel's shortcuts SHALL keep working. The keyboard SHALL NOT be left on an element that is not shown.

#### Scenario: Model picker, then session list
- **GIVEN** the model picker is open
- **WHEN** the user presses Cmd/Ctrl+P
- **THEN** the model picker closes, the session list is open with its search focused, and Esc closes the list

#### Scenario: Session list, then model picker
- **GIVEN** the session list is open
- **WHEN** the user presses Cmd/Ctrl+M
- **THEN** the session list closes and the model picker is open

#### Scenario: Alternating keys
- **WHEN** the user presses Cmd/Ctrl+M and Cmd/Ctrl+P alternately, in a conversation or in a new quick chat
- **THEN** at most one sheet is open after each key, the keyboard is inside the panel, and Esc, Esc closes the sheet and then the panel

### Requirement: Shortcut hints in the platform's notation
Every tooltip in the panel that names a shortcut SHALL show the key actually bound to that action, in the platform's notation (for example ⌘P on macOS and Ctrl+P on Windows and Linux).

#### Scenario: Tooltip on macOS
- **WHEN** the user hovers the model label in the bar on macOS
- **THEN** its tooltip shows ⌘M, not "Cmd/Ctrl+M"
