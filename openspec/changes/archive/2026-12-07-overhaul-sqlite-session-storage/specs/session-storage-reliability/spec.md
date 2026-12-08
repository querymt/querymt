# Spec Delta

## ADDED Requirements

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
