## Purpose

Lets the user of QueryMT Desktop quote parts of a message (an agent reply or their own message) from the text menu, comment on each quote in the list of pending quotes, and send the quotes with their next prompt. The user does not need to copy and paste them into the composer.

## ADDED Requirements

### Requirement: Quote in the transcript's text menu
When the selection ends in a message (an agent reply or the user's own message), the transcript's right-click menu SHALL list "Copy", "Select all" and "Quote", in that order. Without a selection, or when the selection ends outside a message, the menu SHALL hold no Quote item.

#### Scenario: Text menu on a selected reply
- **GIVEN** the user selected text in an agent reply
- **WHEN** they right-click the selection
- **THEN** the menu lists Copy, Select all and Quote

#### Scenario: Quote from the user's own message
- **GIVEN** the user selected part of one of their own messages
- **WHEN** they right-click the selection
- **THEN** the menu lists Copy, Select all and Quote

#### Scenario: Text menu without a selection
- **WHEN** the user right-clicks a message with no selection
- **THEN** the menu holds Select all and no Quote item

#### Scenario: Selection ending outside a message
- **GIVEN** the user dragged from their own message down past the agent reply into the empty transcript below it
- **WHEN** they right-click the reply
- **THEN** the menu holds no Quote item

### Requirement: Quote adds a pending quote
Picking "Quote" SHALL add the selected text to the session's pending quotes, without a comment, and clear the selection. The quoted text SHALL be what Copy copies for the same selection, without its leading and trailing whitespace. The quotes list SHALL stay open or closed as it was; the quote's comment is written in that list.

#### Scenario: Quote from the text menu
- **GIVEN** the user selected "Which database should I use?" in an agent reply and the session has no pending quotes
- **WHEN** they pick "Quote" in the text menu
- **THEN** the session has one pending quote "Which database should I use?" without a comment, the quote count shows 1 and the selection is cleared

### Requirement: No floating quote control
Selecting text in the transcript SHALL NOT show a floating control over it: quoting is offered only in the text menu.

#### Scenario: Selecting part of a reply
- **WHEN** the user drags across words of a message and releases the button
- **THEN** the text is selected and no button or input appears next to it

### Requirement: Pending-quotes count by the composer
While the session has pending quotes, the dock row above the composer SHALL show a quote count: a quote icon and the number of pending quotes, next to the waiting-messages bubble and with the same look. Its tooltip SHALL read "N pending quote" or "N pending quotes". With no pending quotes the count SHALL NOT show.

#### Scenario: Count of pending quotes
- **GIVEN** the user added two quotes in the open session
- **WHEN** the session view is shown
- **THEN** the dock row shows a quote count of 2

#### Scenario: No pending quotes, no count
- **WHEN** the session has no pending quotes
- **THEN** the dock row shows no quote count

### Requirement: Pending-quotes list
Clicking the quote count SHALL toggle a list above the dock row, built like the waiting-messages list. It SHALL have one row per pending quote, in the order added, showing the quote, its comment field, a copy button and a remove button. At most one of this list and the waiting-messages list SHALL be open, and Escape SHALL close it. Removing the last quote SHALL close the list.

#### Scenario: List rows in the order added
- **GIVEN** the user quoted "A" and then "B"
- **WHEN** they click the quote count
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
- **THEN** the list closes and the quote count is gone

#### Scenario: One dock list at a time
- **GIVEN** the waiting-messages list is open
- **WHEN** the user clicks the quote count
- **THEN** the quotes list opens and the waiting-messages list closes

### Requirement: Comments are separate from the composer
Each pending quote SHALL have its own comment, edited in its row of the quotes list. The comment SHALL be kept as it is typed. Editing a comment SHALL NOT change the composer's text, and editing the composer SHALL NOT change a comment. A quote whose comment is empty or only whitespace SHALL be sent as a quote without a comment.

#### Scenario: Typing a comment leaves the draft alone
- **GIVEN** the composer holds "Thanks" and a pending quote has focus in its comment field
- **WHEN** the user types "Use Postgres"
- **THEN** the quote's comment is "Use Postgres" and the composer still holds "Thanks"

### Requirement: Quotes are sent as Markdown before the typed text
When a prompt is sent, the text SHALL be each pending quote in the order added, then, if there are quotes and typed text, a `---` rule and the trimmed typed text, parts separated by one blank line. Without quotes the text SHALL be sent as typed, with no rule. A quote SHALL be its text with each line prefixed by `> ` (an empty line by `>`), followed, if it has a comment, by a blank line and the trimmed comment. The prompt SHALL go out as today, in one text content block with any attachments.

#### Scenario: Typed text with a plain and a commented quote
- **GIVEN** the composer holds "See below", pending quotes are "Use SQLite?" with the comment "No, Postgres" and then "Step 2\nStep 3" without a comment
- **WHEN** the user sends
- **THEN** the prompt text is "> Use SQLite?\n\nNo, Postgres\n\n> Step 2\n> Step 3\n\n---\n\nSee below"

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
- **THEN** the session has no pending quotes and the quote count is gone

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
- **THEN** the steer's text is "> Step 3\n\n---\n\nStop here", the waiting-messages list shows that text, and no quote is pending

### Requirement: Pending quotes belong to their session
Pending quotes SHALL belong to the session they were quoted from. Opening another session SHALL show that session's own quotes. Returning SHALL show the first session's quotes again, as long as the app runs. Every view showing the same session SHALL show the same pending quotes. Pending quotes SHALL NOT be saved across an app restart.

#### Scenario: Switching sessions keeps quotes with their session
- **GIVEN** session A has one pending quote and session B has none
- **WHEN** the user opens B, sends a prompt there, and opens A again
- **THEN** B's prompt carried no quote and A still shows one pending quote

#### Scenario: Same session in the quick panel
- **GIVEN** session A has one pending quote in the main window
- **WHEN** the user shows A in the quick panel
- **THEN** the quick panel's dock shows a quote count of 1

### Requirement: No quoting in a read-only session
A session that takes no prompts (archived or handed off) SHALL NOT offer Quote in the text menu.

#### Scenario: Read-only session
- **GIVEN** an archived session is open
- **WHEN** the user selects text in an agent reply and right-clicks it
- **THEN** the text menu holds no Quote item

### Requirement: Sent quotes show as blockquotes in the transcript
The user's own message SHALL show the sent text as Markdown, as every user message does, so each quote shows as a blockquote with its comment under it, and a rule sets the typed text apart below them. This SHALL hold while the message waits, in the transcript once the agent echoes it, and after the session is reloaded.

#### Scenario: Own message with a quote
- **GIVEN** the user sent "See below" with a quote "Use SQLite?" commented "No"
- **WHEN** the agent echoes the message into the transcript
- **THEN** the user message shows a blockquote "Use SQLite?", the paragraph "No", a horizontal rule and then "See below"

### Requirement: Quoting in the web build
The web build SHALL offer the same text-menu Quote, quotes list and send behaviour as the native app for pointer selections. Copying a quote SHALL use the clipboard the web build's other copy buttons use.

#### Scenario: Quote in the browser
- **GIVEN** the web build is open on a session with an agent reply
- **WHEN** the user selects text in the reply with the mouse, right-clicks it and picks "Quote"
- **THEN** the quote is pending and the quote count shows 1
