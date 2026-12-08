# session-storage-footprint Specification

## Purpose

Bounds the disk space stored sessions take: large content and tool definitions are kept once however many message parts, events and forks contain them, existing databases are converted without blocking use, and space freed by deletions is returned to the file system.

## Requirements

### Requirement: Large content is stored once
Text of 1024 bytes or more inside a stored message part or journal event SHALL be stored once per session database, however many parts, events and sessions contain the same text. Two texts are the same only when they are byte-for-byte identical. Text shorter than 128 bytes SHALL be stored inline with its part or event.

#### Scenario: Tool call content is shared between parts and events
- **WHEN** a tool call is stored whose 4 KiB arguments text is byte-for-byte the same in its tool-use part, its tool-result part and its tool-call-start event, and whose single 100 KiB text result is the same in its tool-result part and its tool-call-end event
- **THEN** the database holds exactly one copy of the arguments text and one copy of the result text

#### Scenario: Differently written arguments are stored separately
- **WHEN** a tool call's arguments are stored as 4 KiB of indented JSON in its tool-use part and as the compact form of the same JSON in its tool-call-start event
- **THEN** the database holds both texts
- **AND** the part and the event each read back exactly the text that was written to them

#### Scenario: Assistant reply is shared between its part and its event
- **WHEN** an assistant reply of 8 KiB is stored as a message part and reported by an assistant-message-stored event
- **THEN** the database holds exactly one copy of the reply text

#### Scenario: Short text stays inline
- **WHEN** a message part holding 100 bytes of text is stored
- **THEN** the text is stored with the part and no shared content is created for it

### Requirement: Stored content reads back unchanged
Reading a message part or event SHALL return exactly the content that was written, byte for byte, whether its text was stored inline or shared. Text that has the form of an internal content reference SHALL be returned unchanged and SHALL NOT be resolved as a reference.

#### Scenario: Shared content round-trips
- **WHEN** a tool result of 100 KiB containing multi-byte characters, quotes, backslashes and control characters is stored and the session's history and events are read
- **THEN** the part and the event carry text identical to what was written

#### Scenario: Text that looks like a reference is preserved
- **WHEN** a user prompt whose text equals the internal reference form of an existing shared content entry is stored and read back
- **THEN** the prompt text read back equals the text written and is not replaced by that entry's content

#### Scenario: Threshold counts bytes
- **WHEN** a text of 600 characters that encodes to 1200 bytes is stored
- **THEN** it is stored as shared content and reads back unchanged

### Requirement: Forks share content with their source
Forking a session SHALL NOT store another copy of content of 1024 bytes or more that the fork inherits. Changing or deleting either session afterwards SHALL NOT change what the other session reads.

#### Scenario: Fork adds no content copy
- **WHEN** a session holding 10 MiB of tool results is forked at its last message
- **THEN** the database file grows by less than 1 MiB
- **AND** the fork's history equals the source's history up to the fork point

#### Scenario: Deleting the source keeps the fork readable
- **WHEN** a session is forked and the source session is then deleted
- **THEN** the fork's full message history and events read back unchanged

#### Scenario: Marking results compacted in a fork leaves the source unchanged
- **WHEN** a fork marks an inherited tool result as compacted
- **THEN** the source session's copy of that tool result is not marked compacted and its content is unchanged

### Requirement: Tool definitions are stored once
A tool definition recorded in a session's stored tool list, in a tool change or in a tools-available event SHALL be stored once per session database for each distinct definition, however many sessions, tool lists and events contain it, and whatever its size.

#### Scenario: Reloading a session stores no further definitions
- **WHEN** a session offering 30 tools is loaded five times and each load records a tools-available event with the same 30 definitions
- **THEN** the database holds one copy of each of the 30 definitions
- **AND** each of the five events reads back with all 30 definitions in their original order

#### Scenario: Tool list and tools-available event share definitions
- **WHEN** a session stores a tool list of 30 definitions and a tools-available event with the same 30 definitions
- **THEN** the database holds one copy of each of the 30 definitions

#### Scenario: Two sessions with the same tools share their definitions
- **WHEN** two sessions each store a tool list of the same 30 tool definitions
- **THEN** the database holds one copy of each of the 30 definitions
- **AND** each session's stored tool list reads back with all 30 definitions in their original order

#### Scenario: A changed definition is stored separately
- **WHEN** a second session stores the same tool list with one tool's description changed
- **THEN** the database holds 31 definitions, and each session reads back its own version of the changed tool

### Requirement: Unreferenced content is removed
When the last message part or event that contains a piece of shared content is deleted, by rewind, by replacement of a remote session's copy or by session deletion, that content SHALL be removed in the same operation. Content still contained in another part or event SHALL be kept.

#### Scenario: Last reference removes the content
- **WHEN** the only session containing a 100 KiB tool result is deleted
- **THEN** the database no longer holds that result text

#### Scenario: Content with a remaining reference is kept
- **WHEN** a session is rewound past a tool result whose text a fork of that session still contains
- **THEN** the fork reads the tool result unchanged

### Requirement: Existing databases are converted in the background
A session database written before shared content existed SHALL be converted in bounded steps after it is opened. Opening the database SHALL NOT wait for conversion. Every session SHALL be fully readable and writable before, during and after conversion, and a conversion that is interrupted SHALL continue from where it stopped the next time the database is opened.

#### Scenario: Sessions are usable before conversion starts
- **WHEN** a database holding unconverted sessions is opened and a session is loaded before any conversion step has run
- **THEN** the load returns the same history and events as before the upgrade

#### Scenario: Conversion removes existing duplicates
- **WHEN** a database in which a 100 KiB tool result is stored in both a message part and an event is converted to completion
- **THEN** the database holds one copy of that text and the session reads back unchanged

#### Scenario: Interrupted conversion resumes
- **WHEN** conversion is stopped after its first step and the database is reopened
- **THEN** conversion continues with the rows not yet converted and finishes without converting any row twice

#### Scenario: Writes during conversion are kept
- **WHEN** a message is added and an event is appended between two conversion steps
- **THEN** both are present and unchanged after conversion completes

### Requirement: Converted database is compacted once
When content conversion has finished and there was something to convert, the database SHALL be compacted by one full `VACUUM`, recorded durably so that it runs once per database; it MAY run once more only if the process stops after the `VACUUM` and before its record is written. A failure SHALL NOT be fatal and SHALL NOT be recorded; it SHALL be logged with its duration and tried again later, never in a loop without pause. A successful run SHALL log the size before and after and the duration.

#### Scenario: Converted database is compacted once
- **WHEN** conversion of a database finishes with free pages left and maintenance continues, and maintenance is then run again and the database is reopened
- **THEN** exactly one `VACUUM` runs after the last conversion step, the database has fewer pages than before it and no free pages, every session reads back unchanged, and no further `VACUUM` runs

#### Scenario: Fresh database skips the compaction
- **WHEN** maintenance runs on a database whose conversion targets are 0
- **THEN** the compaction is recorded as done and no `VACUUM` runs

#### Scenario: Failed compaction is retried
- **WHEN** the `VACUUM` after conversion fails because another connection holds the write lock
- **THEN** the database is unchanged and the compaction is not recorded, the background task does not try again within its pause, and a later maintenance run or open that finds the lock gone runs the `VACUUM` once

### Requirement: Freed space is returned to the file system
Space freed by deleting sessions, by rewinding and by upgrading SHALL be returned to the file system in bounded steps without user action. A database created by an earlier version SHALL gain this behaviour after it is upgraded.

#### Scenario: Database file shrinks after a large session is deleted
- **WHEN** a session holding 50 MiB of content that no other session contains is deleted and maintenance has run to completion
- **THEN** the database file is at least 40 MiB smaller than before the deletion

#### Scenario: Upgraded database returns freed space
- **WHEN** a database created by an earlier version is upgraded, a session is deleted and maintenance has run to completion
- **THEN** the database reports no free pages

### Requirement: Write-ahead log size is bounded
A connection to a session database file SHALL limit the write-ahead log file to 64 MiB once its content has been checkpointed.

#### Scenario: Connection reports the log limit
- **WHEN** a session store is opened on a database file
- **THEN** its connection reports a journal size limit of 67108864 bytes
