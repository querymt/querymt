# session-history-truncation Specification

## Purpose

Defines where rewinding and forking cut a session's message history and which message ids they accept, so the cut always matches the history a reader sees and never touches another session's messages.

## Requirements

### Requirement: Rewind cuts at the message's history position
Rewinding a session to a message SHALL remove that message and every message after it in message history order, with their parts, and SHALL NOT remove any message before it in that order. It SHALL report the number of messages removed.

#### Scenario: Rewind removes the target and later messages
- **WHEN** a session with messages M1 to M5 in history order is rewound to M3
- **THEN** the session's history is M1, M2 and the rewind reports 3 removed messages

#### Scenario: Rewind follows history order when storage order differs
- **WHEN** a session holds a message that was stored last but whose creation time places it second in history order, and the session is rewound to the message in third position
- **THEN** the message in second position is kept and every message from the third position on is removed

### Requirement: Fork copies up to the message's history position
Forking a session at a message SHALL give the fork the messages up to and including that message in message history order, and no message after it in that order.

#### Scenario: Fork holds the history up to the fork point
- **WHEN** a session with messages M1 to M5 in history order is forked at M3
- **THEN** the fork's history is copies of M1, M2 and M3 in that order

#### Scenario: Fork follows history order when storage order differs
- **WHEN** a session holds a message that was stored last but whose creation time places it second in history order, and the session is forked at the message in third position
- **THEN** the fork's history holds the first three messages in history order, including the one stored last

### Requirement: A cut point must belong to the session
Rewinding to or forking at a message id that is not a message of that session SHALL fail with an error naming the message id. It SHALL NOT remove or copy any message and SHALL NOT create a session.

#### Scenario: Rewind to another session's message is rejected
- **WHEN** session A is rewound to a message id that belongs to session B
- **THEN** the rewind fails with an error naming that message id
- **AND** the histories of A and B are unchanged

#### Scenario: Fork at another session's message is rejected
- **WHEN** session A is forked at a message id that belongs to session B
- **THEN** the fork fails with an error naming that message id and no new session exists

#### Scenario: Unknown message id is rejected
- **WHEN** a session is rewound to a message id that no session holds
- **THEN** the rewind fails with an error naming that message id and the session's history is unchanged

### Requirement: The cut point check and the cut are one step
The check that a message belongs to the session and the removal or copy that follows SHALL see the same stored state. A message added to the session while the operation runs SHALL be either wholly before the operation or wholly after it.

#### Scenario: Message added during a rewind is not half-removed
- **WHEN** a message is added to a session while that session is being rewound
- **THEN** afterwards the added message is either present with all of its parts or absent with none of them
