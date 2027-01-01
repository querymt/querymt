# Temporary questions in Desktop

## Purpose

Ask a question in the open session while keeping the main conversation and the agent's work unchanged.

## ADDED Requirements

### Requirement: The draft is the question

Desktop SHALL treat `/btw` at the start of the trimmed composer text, followed by whitespace or the end of the draft, as a temporary question. Compose the text after the prefix with pending quotes and comments as in an ordinary message. It MUST NOT hold aside another draft or send the question through the ordinary prompt, queue, steering or command-expansion path. Empty questions are rejected. Only acceptance clears the submitted revision.

#### Scenario: Prefix an existing draft
- **WHEN** a user prefixes an existing multiline draft with `/btw ` and sends while work is running
- **THEN** the entire remainder and pending quotes are composed once in ordinary message order, regardless of the queue or steering selection
- **AND** submitted quotes, comments, text and files stay in the composer until acceptance
- **AND** `/btwMore` and `/btw` inside a sentence keep their usual behavior

#### Scenario: Choose from the palette or complete inline
- **WHEN** the user chooses `/btw` from the palette with `/compact notes` already drafted
- **THEN** the composer contains `/btw /compact notes`, without sending or executing `/compact`
- **AND** inline completion of `/bt notes` replaces only `/bt` and keeps the remaining text and attachments

#### Scenario: Send while the agent works
- **WHEN** an eligible question is drafted while the ordinary controls would offer Steer, Queue or only Stop
- **THEN** Send and its shortcut submit the same side question, not a steer or queued prompt, and the independent Stop action still controls the main run
- **AND** the palette applies the same session availability rules without requiring permission to steer or queue

#### Scenario: Keep edits across a delayed reply
- **WHEN** the user edits the draft or changes sessions after sending but before acceptance
- **THEN** acknowledgment clears only unchanged submitted input in its original session, preserving newer text, files, quotes, edited comments and another session's input

### Requirement: Ordinary attachments and refusal recovery

Desktop SHALL send pictures, PDFs and text files using ordinary message handling and limits, treating JSON as text. It MUST refuse the entire draft locally before sending any of it if any file is outside those classes. Every pre-acceptance rejection SHALL leave text, quotes and attachments intact and give the reason. A provider refusal before visible answer text SHALL restore submitted input. Never fall back to ordinary chat.

#### Scenario: Ask with supported attachments
- **WHEN** the question includes a picture, PDF and UTF-8 text files including JSON
- **THEN** the normal image check runs before acceptance, PDFs go to the selected adapter without predicting support, and JSON follows the existing text conversion path
- **AND** ordinary prompt limits apply without a separate side-question limit or file delivery check

#### Scenario: Restore a refused question
- **WHEN** the provider refuses after acceptance but before the first visible answer text
- **THEN** Desktop shows the provider's reason and puts the `/btw` question, submitted quotes with comments and files back in the originating composer once, preserving text and files added meanwhile
- **AND** it does not automatically resubmit; failure after visible answer text does not put the question back

#### Scenario: Reject the mixed draft locally
- **WHEN** a supported attachment and any other file such as an archive appear together
- **THEN** no part of the draft is transmitted, every file stays attached and Desktop says "Only pictures, PDFs and text files can go with /btw. Remove the other files and try again."

#### Scenario: Explain a session owned elsewhere
- **WHEN** a user submits in a session attached through mesh but owned by another node
- **THEN** Desktop keeps the draft intact and says "This session belongs to another machine, so /btw is unavailable here."
- **AND** neither a direct WebSocket connection to the owner nor remote model inference alone triggers that refusal

#### Scenario: Refuse without fallback
- **WHEN** the question is blank, the session is unavailable, the agent lacks support, another question is active or the agent rejects admission
- **THEN** Desktop keeps all input and explains why without creating a turn, including on an older agent that would treat the prefix as ordinary text

### Requirement: One quiet inline answer

The accepted exchange SHALL appear temporarily in the originating session's chat with subdued existing colors and the regular reply copy icon and feedback. It SHALL NOT create another chat, a follow-up thread, a list of questions or a saved chat entry. The answer SHALL grow in place without forcing a scroll or changing tail-follow preference. A new accepted question replaces the previous finished exchange. Navigation preserves it. Dismissal or explicit reload removes it.

#### Scenario: Read and copy an answer
- **WHEN** the answer streams beside ongoing work in light and dark themes
- **THEN** the question and answer are distinguishable from ordinary turns without a bright panel, the answer uses ordinary chat Markdown, and the normal copy action copies just the answer and gives its usual feedback
- **AND** reading older messages keeps the same place while a reader following the tail continues following it

#### Scenario: Switch and dismiss
- **WHEN** the user navigates from A to B and back to A during streaming or after the answer finishes while away
- **THEN** only A shows its live or completed exchange, even when navigation recreated the session view
- **AND** dismissing the visible row removes it, late updates cannot resurrect it and a later question has no earlier exchange as context

#### Scenario: Disconnect keeps completed or partial answers
- **WHEN** the Desktop loses its agent connection
- **THEN** a finished answer remains visible, and an unfinished answer with visible text remains visible and is marked interrupted
- **AND** if the accepted question has no visible text, Desktop restores its submitted text, files and quotes once without overwriting newer edits, as for early refusal

#### Scenario: Reload clears the exchange
- **WHEN** the user explicitly reloads a session with a pending, streaming or completed question
- **THEN** Desktop forgets that exchange, cancels matching side work and ignores late acknowledgments and output without affecting the main run or other sessions
