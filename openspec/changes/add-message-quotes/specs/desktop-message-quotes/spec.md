## Purpose

Lets the user of QueryMT Desktop quote parts of an agent's reply, with or without a comment on each, and send the quotes with their next prompt. The user does not need to copy and paste them into the composer.

## ADDED Requirements

### Requirement: Quote button on a selection in an agent reply
When a pointer selection ends in an agent reply and the drag is over, the app SHALL show a floating pill with a quote icon and the label "Quote" just below the end of the selection. The pill SHALL NOT show while the drag is in progress, when the selection is cleared, or when the end of the selection is not on screen. It SHALL NOT show for a selection that ends outside an agent reply.

#### Scenario: Selecting part of a reply shows the Quote button
- **GIVEN** an open session whose transcript holds an agent reply
- **WHEN** the user drags across words of the reply and releases the button
- **THEN** a pill labelled "Quote" shows below the end of the selection

#### Scenario: No Quote button while dragging
- **WHEN** the user is still dragging across a reply
- **THEN** no Quote pill shows

#### Scenario: No Quote button for a user message
- **WHEN** the user selects text in one of their own messages
- **THEN** no Quote pill shows

#### Scenario: Quote button goes with the selection
- **GIVEN** the Quote pill shows
- **WHEN** the user clicks elsewhere in the transcript and the selection is cleared
- **THEN** the pill is gone

### Requirement: Quote button tooltip names the Alt action
Hovering the Quote pill SHALL show a tooltip with the text "Quote without comment" and the Alt key hint in the platform's notation: ⌥ on macOS and Alt elsewhere.

#### Scenario: Tooltip on the Quote button
- **GIVEN** the Quote pill shows
- **WHEN** the pointer rests on it
- **THEN** a tooltip reads "Quote without comment" with the Alt key hint

### Requirement: Click quotes with a comment
A click on the Quote pill without Alt SHALL add the selected text as a pending quote of the session. It SHALL then clear the selection, open the pending-quotes list and put keyboard focus in the new quote's comment field. The quoted text SHALL be what Copy copies for the same selection, without its leading and trailing whitespace.

#### Scenario: Click on the Quote button
- **GIVEN** the user selected "Which database should I use?" in an agent reply
- **WHEN** they click the Quote pill
- **THEN** the session has one pending quote "Which database should I use?", the quotes list is open and its comment field has focus

### Requirement: Alt+click quotes without a comment
A click on the Quote pill with Alt held (Option on macOS) SHALL add the selected text as a pending quote with no comment and clear the selection. It SHALL NOT open the quotes list or move the focus.

#### Scenario: Alt+click on the Quote button
- **GIVEN** the session has no pending quotes and the user selected text in an agent reply
- **WHEN** they click the Quote pill with Alt held
- **THEN** the pending-quotes count shows 1, the quotes list stays closed and the focus stays where it was

### Requirement: Quote items in the transcript's context menu
When the selection ends in an agent reply, the transcript's right-click menu SHALL list "Copy", "Quote", "Quote with comment" and "Select all", in that order. "Quote" SHALL act as Alt+click on the Quote pill and "Quote with comment" as a plain click. Without a selection, or when the selection ends outside an agent reply, the menu SHALL hold no Quote items.

#### Scenario: Context menu on a selected reply
- **GIVEN** the user selected text in an agent reply
- **WHEN** they right-click the selection
- **THEN** the menu lists Copy, Quote, Quote with comment and Select all

#### Scenario: Quote from the context menu
- **GIVEN** the context menu is open on a selection in an agent reply
- **WHEN** the user picks "Quote"
- **THEN** a pending quote without a comment is added and the quotes list stays closed

#### Scenario: Quote with comment from the context menu
- **GIVEN** the context menu is open on a selection in an agent reply
- **WHEN** the user picks "Quote with comment"
- **THEN** a pending quote is added, the quotes list opens and the new quote's comment field has focus

#### Scenario: Context menu without a reply selection
- **WHEN** the user right-clicks a user message with no selection
- **THEN** the menu holds Select all and no Quote items

### Requirement: Pending-quotes count by the composer
While the session has pending quotes, the dock row above the composer SHALL show a pill with a quote icon and the number of pending quotes, next to the waiting-messages bubble and with the same look. Its tooltip SHALL read "N pending quote" or "N pending quotes". With no pending quotes the pill SHALL NOT show.

#### Scenario: Count of pending quotes
- **GIVEN** the user added two quotes in the open session
- **WHEN** the session view is shown
- **THEN** the dock row shows a quote pill with the count 2

#### Scenario: No pending quotes, no pill
- **WHEN** the session has no pending quotes
- **THEN** the dock row shows no quote pill

### Requirement: Pending-quotes list
Clicking the quote pill SHALL toggle a list above the dock row, built like the waiting-messages list. It SHALL have one row per pending quote, in the order added, showing the quote, its comment field, a copy button and a remove button. At most one of this list and the waiting-messages list SHALL be open, and Escape SHALL close it. Removing the last quote SHALL close the list.

#### Scenario: List rows in the order added
- **GIVEN** the user quoted "A" and then "B"
- **WHEN** they click the quote pill
- **THEN** the list shows a row for "A" above a row for "B"

#### Scenario: Copy a pending quote
- **GIVEN** a pending quote "A" with the comment "Yes"
- **WHEN** the user clicks that row's copy button
- **THEN** the clipboard holds `> A`, a blank line and `Yes`

#### Scenario: Remove a pending quote
- **GIVEN** pending quotes "A" and "B"
- **WHEN** the user removes "A"
- **THEN** only "B" is pending and the count shows 1

#### Scenario: Removing the last quote closes the list
- **GIVEN** the quotes list is open with one quote
- **WHEN** the user removes it
- **THEN** the list closes and the quote pill is gone

#### Scenario: One dock list at a time
- **GIVEN** the waiting-messages list is open
- **WHEN** the user clicks the quote pill
- **THEN** the quotes list opens and the waiting-messages list closes

### Requirement: Comments are separate from the composer
Each pending quote SHALL have its own comment, edited in its row of the quotes list. The comment SHALL be kept as it is typed. Editing a comment SHALL NOT change the composer's text, and editing the composer SHALL NOT change a comment. A quote whose comment is empty or only whitespace SHALL be sent as a quote without a comment.

#### Scenario: Typing a comment leaves the draft alone
- **GIVEN** the composer holds "Thanks" and a pending quote has focus in its comment field
- **WHEN** the user types "Use Postgres"
- **THEN** the quote's comment is "Use Postgres" and the composer still holds "Thanks"

### Requirement: Quotes are sent as Markdown after the typed text
When a prompt is sent, the text SHALL be the trimmed typed text, then each pending quote in the order added, parts separated by one blank line. A quote SHALL be its text with each line prefixed by `> ` (an empty line by `>`), followed, if it has a comment, by a blank line and the trimmed comment. The prompt SHALL go out as today, in one text content block with any attachments.

#### Scenario: Typed text with a plain and a commented quote
- **GIVEN** the composer holds "See below", pending quotes are "Use SQLite?" with the comment "No, Postgres" and then "Step 2\nStep 3" without a comment
- **WHEN** the user sends
- **THEN** the prompt text is "See below\n\n> Use SQLite?\n\nNo, Postgres\n\n> Step 2\n> Step 3"

#### Scenario: Attachments go with quotes
- **GIVEN** the composer holds an attached file and one pending quote
- **WHEN** the user sends
- **THEN** the prompt has the quote's text block and the attachment

### Requirement: Quotes alone can be sent
With pending quotes and an empty composer, the send button SHALL be enabled. The send keys SHALL send a prompt made of the quotes alone.

#### Scenario: Send only quotes
- **GIVEN** the composer is empty and the session has one pending quote "Why?" with the comment "Explain"
- **WHEN** the user presses the send keys
- **THEN** the prompt text is "> Why?\n\nExplain"

### Requirement: Sending clears the pending quotes
The pending quotes of a session SHALL be cleared when a prompt that carries them is handed to the agent connection, at the same moment the composer is cleared. A send that the composer refuses SHALL keep them. Refusals include a disconnected agent, a loading or read-only session and a blocked command.

#### Scenario: Quotes cleared after sending
- **GIVEN** two pending quotes
- **WHEN** the user sends a prompt
- **THEN** the session has no pending quotes and the quote pill is gone

#### Scenario: Refused send keeps quotes
- **GIVEN** one pending quote and the agent is disconnected
- **WHEN** the user presses the send keys
- **THEN** nothing is sent and the quote is still pending

### Requirement: Slash commands leave quotes pending
When the composer's text is a recognised slash command, the command SHALL be sent without the pending quotes, and the quotes SHALL stay pending for the next prompt.

#### Scenario: Command sent without quotes
- **GIVEN** one pending quote and the composer holds `/compact`, an advertised command
- **WHEN** the user sends
- **THEN** the agent receives `/compact` alone and the quote is still pending

### Requirement: Steered and queued messages carry quotes
While the agent works, a message sent as a steer or queued SHALL carry the pending quotes in the same format as an ordinary prompt, and they SHALL be cleared. The waiting-messages list SHALL show the full sent text, quotes included, and its copy button SHALL copy that text.

#### Scenario: Steer with quotes
- **GIVEN** the agent is running, delivery is Steer, the composer holds "Stop here" and one pending quote "Step 3"
- **WHEN** the user sends
- **THEN** the steer's text is "Stop here\n\n> Step 3", the waiting-messages list shows that text, and no quote is pending

### Requirement: Pending quotes belong to their session
Pending quotes SHALL belong to the session they were quoted from. Opening another session SHALL show that session's own quotes. Returning SHALL show the first session's quotes again, as long as the app runs. Every view showing the same session SHALL show the same pending quotes. Pending quotes SHALL NOT be saved across an app restart.

#### Scenario: Switching sessions keeps quotes with their session
- **GIVEN** session A has one pending quote and session B has none
- **WHEN** the user opens B, sends a prompt there, and opens A again
- **THEN** B's prompt carried no quote and A still shows one pending quote

#### Scenario: Same session in the quick panel
- **GIVEN** session A has one pending quote in the main window
- **WHEN** the user shows A in the quick panel
- **THEN** the quick panel's dock shows a quote pill with the count 1

### Requirement: No quoting in a read-only session
A session that takes no prompts (archived or handed off) SHALL offer neither the Quote pill nor the Quote items of the context menu.

#### Scenario: Read-only session
- **GIVEN** an archived session is open
- **WHEN** the user selects text in an agent reply
- **THEN** no Quote pill shows and the context menu holds no Quote items

### Requirement: Sent quotes show as blockquotes in the transcript
The user's own message SHALL show the sent text as Markdown, as every user message does, so each quote shows as a blockquote with its comment under it. This SHALL hold while the message waits, in the transcript once the agent echoes it, and after the session is reloaded.

#### Scenario: Own message with a quote
- **GIVEN** the user sent "See below" with a quote "Use SQLite?" commented "No"
- **WHEN** the agent echoes the message into the transcript
- **THEN** the user message shows "See below", a blockquote "Use SQLite?" and the paragraph "No"

### Requirement: Quoting in the web build
The web build SHALL offer the same Quote pill, tooltip, context-menu items, quotes list and send behaviour as the native app for pointer selections. Copying a quote SHALL use the clipboard the web build's other copy buttons use.

#### Scenario: Quote in the browser
- **GIVEN** the web build is open on a session with an agent reply
- **WHEN** the user selects text in the reply with the mouse and clicks the Quote pill
- **THEN** the quote is pending and the quotes list opens with its comment field focused
