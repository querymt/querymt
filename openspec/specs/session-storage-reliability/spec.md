# session-storage-reliability Specification

## Purpose

Keeps the local session store usable after an individual storage operation fails, keeps event stream setup from stalling async execution, and preserves the cause of storage failures for callers.

## Requirements

### Requirement: A failed storage operation does not disable the store
When one session storage operation fails, including by panicking, QueryMT SHALL report an error for that operation only. Later storage operations on the same store SHALL run normally and SHALL NOT fail because of the earlier failure.

#### Scenario: Storage keeps working after an operation panics
- **WHEN** a storage operation panics while it holds the session database connection
- **THEN** that operation returns an error to its caller
- **AND** a following session load, event append and session list each succeed

#### Scenario: Storage keeps working after an operation returns an error
- **WHEN** a storage operation fails with a database error
- **THEN** the next storage operation on the same store succeeds

### Requirement: Opening an event stream does not block async execution
Creating a session's event stream SHALL NOT wait on the session database connection on an async runtime worker thread. Event numbering for a newly opened stream SHALL continue after the highest sequence number already stored for that session.

#### Scenario: Stream opens while the connection is busy
- **WHEN** a long storage operation holds the database connection and another task opens a session event stream on a single-worker async runtime
- **THEN** other async tasks on that runtime keep making progress while the stream is opened

#### Scenario: Reopened stream continues numbering
- **WHEN** a session has stored events up to sequence number N and its event stream is opened in a new process
- **THEN** the first event emitted on that stream is numbered N + 1

### Requirement: Storage failures keep their cause
A storage failure reported to callers SHALL identify its kind: not found, database error, serialization error, or an aborted or panicked storage task. The original error SHALL stay available as the error's source. A storage task that panicked SHALL be reported as a task failure, not as a generic message.

#### Scenario: Panicked storage task is reported as a task failure
- **WHEN** a storage operation panics
- **THEN** the caller receives a task-failure error whose source is the task's join error

#### Scenario: Storage error converted for a provider caller keeps its source
- **WHEN** a session storage error is converted into an LLM error for a provider-facing caller
- **THEN** the converted LLM error's message includes the message of every error in the storage error's source chain, including the original database error

### Requirement: Delegation claims retry only transient storage errors
When claiming a delegation fails because the database is busy or locked, QueryMT SHALL retry up to three attempts in total. Any other claim failure SHALL be returned after the first attempt, with its storage error kind intact.

#### Scenario: Busy database claim is retried
- **WHEN** the first claim attempt fails because the database is busy and the second succeeds
- **THEN** the delegation is claimed

#### Scenario: Non-transient claim failure is not retried
- **WHEN** a claim attempt fails because the stored delegation status cannot be decoded
- **THEN** exactly one claim attempt is made and a database error is returned

#### Scenario: Missing delegation is a claim outcome, not a failure
- **WHEN** a delegation that does not exist is claimed
- **THEN** exactly one claim attempt is made and the result reports the delegation as not found

### Requirement: A failed sequence read is not replaced by zero
When reading the highest stored event number of a session fails, that session's event stream SHALL fail: every durable write on it SHALL return the storage error, and the stream SHALL number, store and publish nothing. Opening the stream does no I/O, so the error surfaces on the first durable write rather than on the open. QueryMT SHALL NOT continue as if the session had no stored events. A read-only subscriber of the session SHALL receive no event from the failed stream, neither durable nor ephemeral; it sees the session's events again once a replacement stream has read the highest number.

#### Scenario: Durable writes fail when the highest number cannot be read
- **WHEN** a session has stored events up to number N and reading its highest stored number fails with a database error
- **THEN** the first durable write on the session's event stream returns that database error, and later writes on that stream return a storage error as well
- **AND** no event numbered N or lower is emitted for the session
- **AND** a subscriber of the session receives no event from that stream

#### Scenario: Stream opens normally after the failure clears
- **WHEN** the same session's event stream is opened again and the read succeeds, where N is the highest stored event number and F is the session's floor: the highest event number already issued for the session, including numbers issued by retired streams (for example to ephemeral events) that were never stored
- **THEN** the first event emitted on the stream is numbered max(N, F) + 1

### Requirement: An undecodable stored event is identified
When a stored event cannot be decoded, the read that encountered it SHALL fail with a serialization error that names the session and the event's global number, and that keeps the decode error as its source.

#### Scenario: Corrupt event names itself
- **WHEN** a session's event stream is read and the event with global number 42 holds content that cannot be decoded
- **THEN** the read returns a serialization error whose message contains the session id and the number 42
- **AND** the error's source chain includes the decode error

### Requirement: Marking tool results compacted reads only the named results
Marking tool results as compacted SHALL change exactly the stored results whose call ids are named and that are not already marked, SHALL report how many it changed, and SHALL NOT fail because another tool result of the session cannot be decoded.

#### Scenario: Only named results are marked
- **WHEN** two of a session's five tool results are named to be marked compacted
- **THEN** the operation reports 2 and exactly those two results carry a compaction time

#### Scenario: Already marked results are not counted again
- **WHEN** the same two call ids are named a second time
- **THEN** the operation reports 0 and their compaction times are unchanged

#### Scenario: Unrelated corrupt result does not fail marking
- **WHEN** a session holds a tool result whose content cannot be decoded and a different tool result is named to be marked compacted
- **THEN** the operation reports 1 and the named result carries a compaction time
