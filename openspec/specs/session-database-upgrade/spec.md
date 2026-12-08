# session-database-upgrade Specification

## Purpose

Defines how a session database moves to a newer schema: each step is applied completely or not at all, processes starting together do not break each other, and stored history and event numbering survive the upgrade.

## Requirements

### Requirement: Upgrade steps are atomic
Each schema upgrade step introduced from this version on SHALL be applied and recorded as one atomic unit. After a failure or a crash during a step, the database SHALL contain none of that step's changes and no record of it, and the next open SHALL apply it.

#### Scenario: Step that fails partway leaves no trace
- **WHEN** an upgrade step fails after it has created some of its tables
- **THEN** opening the database reports the error, none of that step's tables exist and the step is not recorded as applied

#### Scenario: Interrupted upgrade completes on the next open
- **WHEN** a database whose upgrade step failed partway is opened again without the failure
- **THEN** the open succeeds and the step is recorded as applied exactly once

### Requirement: An applied but unrecorded earlier step does not block opening
A database on which an upgrade step from an earlier version was applied but not recorded, because the process stopped between the two, SHALL open successfully. The step SHALL be recorded and its tables and their rows SHALL be left as they are. This covers the earlier steps from `0002_drop_legacy_events` on. `0001_initial_reset` is the baseline reset: it drops every table by design, so it is excluded from these guarantees, and row preservation is required only for the steps the scenarios below exercise with stored rows.

#### Scenario: Unrecorded table-creating step is accepted
- **WHEN** a database on which an earlier version's step created its table and stored a row in it, but did not record the step, is opened
- **THEN** the open succeeds, the step is recorded as applied, and the row is still present

#### Scenario: Every earlier step can be repeated
- **WHEN** for each upgrade step of earlier versions from `0002_drop_legacy_events` on, in turn, a database upgraded up to and including that step has that step's record removed and is opened
- **THEN** every such open succeeds

### Requirement: Concurrent opens both succeed
When two processes open the same session database file while it needs upgrading, each upgrade step SHALL be applied exactly once and both opens SHALL succeed. A process that finds another upgrade in progress SHALL wait for it, for up to five minutes, instead of failing.

#### Scenario: Two opens race on an old database
- **WHEN** two connections open the same database file at the oldest supported schema at the same time
- **THEN** both opens succeed, every upgrade step is recorded exactly once, and both connections can read and write sessions

#### Scenario: Open waits for a running upgrade
- **WHEN** a connection opens a database while another connection holds it for an upgrade step that takes two seconds
- **THEN** the open succeeds after the step completes, without a database-busy error

### Requirement: Upgrade preserves stored history
Upgrading SHALL preserve, for every event and message it retains, the event's content, id, session, global and per-session numbers, timestamp, origin, source node and source number, and every message and message part, in their existing order. The only rows an upgrade removes are leftovers of earlier deletions that meet the cleanup criteria of session-deletion / "Leftovers of earlier deletions are removed once"; all other history is retained, including events relayed from another node for a session id that has neither a session nor a bookmark.

#### Scenario: Journal survives the upgrade
- **WHEN** a database holding local events, events relayed from another node and events without a per-session number is upgraded
- **THEN** each session's event stream reads back the same events with the same ids, numbers, timestamps, origins and content, in the same order

#### Scenario: Remote sync progress survives the upgrade
- **WHEN** a database holding relayed events and sync progress for a remote session is upgraded and one of the already stored events is delivered again
- **THEN** the redelivered event is ignored as a duplicate and the stored progress is unchanged

### Requirement: Event numbers are never reused across an upgrade
Global event numbers issued after an upgrade SHALL be higher than every number issued before it, including numbers of events that had been deleted before the upgrade.

#### Scenario: Numbering continues past deleted events
- **WHEN** a database whose three most recent events were removed by a rewind is upgraded and a new event is appended
- **THEN** the new event's global number is higher than the numbers the three removed events had

### Requirement: Upgraded and fresh databases have the same schema
A database upgraded from the oldest supported schema SHALL have the same tables, columns, indexes and triggers as a database created by this version.

#### Scenario: Upgraded schema equals fresh schema
- **WHEN** a database at the oldest supported schema is upgraded and a new database is created by this version
- **THEN** both list the same tables, columns, indexes and triggers
- **AND** neither holds an index whose columns duplicate a unique constraint or another index of the same table
