# Spec Delta

## ADDED Requirements

### Requirement: Recovery reads are served from indexes
Reading a session's events in a range of per-session numbers, reading the highest per-session number stored for a session, and reading the highest number received from a remote source SHALL each locate their rows through an index in number order. They SHALL NOT read the session's other events and SHALL NOT sort rows in a temporary table.

#### Scenario: Range read uses the per-session order indexes
- **WHEN** the query plan of a range read over a session's per-session numbers is taken on a migrated database
- **THEN** the plan searches the per-session order indexes by session and number range
- **AND** the plan contains no temporary sort and no search that is bounded by session alone

#### Scenario: Range read returns local and relayed events in order
- **WHEN** a session holds locally produced events and events relayed from another node, and a range covering all of them is read
- **THEN** every event in the range is returned once, ordered by per-session number

#### Scenario: Highest remote number is read from the source index
- **WHEN** the query plan of reading the highest number received from one remote source is taken on a migrated database
- **THEN** the plan searches the source identity index by session and source and reads no other row of the session

### Requirement: Latest-per-session event lookups do not read whole journals
Finding a session's most recent finished model request and finding the model selections across sessions SHALL read only events of those kinds. Their cost SHALL NOT grow with the number of other events stored.

#### Scenario: Latest finish reason reads one row per listed session
- **WHEN** the query plan of the session list statistics is taken for one session on a migrated database
- **THEN** the plan searches an index restricted to finished model requests by session and stops after the newest row

#### Scenario: Model selections are read from their own index
- **WHEN** the query plan of the recent-model report is taken on a migrated database
- **THEN** the plan reads an index restricted to model selection events and no other journal rows
