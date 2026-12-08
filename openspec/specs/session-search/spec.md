# session-search Specification

## Purpose

Defines which stored sessions a text search returns as sessions are renamed, moved, retitled and deleted, so results always describe the sessions as they are now.

## Requirements

### Requirement: Search matches a session's current text
A session search SHALL match on the session's current name, working directory, id and title, where the title is the summary of the session's first intent. Text that a session no longer has SHALL NOT match it.

#### Scenario: Renamed session is found by its new name only
- **WHEN** a session named "zebrafish" is renamed to "quokka"
- **THEN** a search for "quokka" returns the session
- **AND** a search for "zebrafish" does not return it

#### Scenario: Session is found by its title once it has one
- **WHEN** a session without a title records its first intent with the summary "migrate billing tables"
- **THEN** a search for "billing" returns the session

#### Scenario: Changed working directory replaces the old one
- **WHEN** a session's working directory changes from a path containing "alpha" to a path containing "beta"
- **THEN** a search for "beta" returns the session and a search for "alpha" does not

### Requirement: Deleted sessions are not searchable
A deleted session SHALL NOT be returned by any search, and its text SHALL NOT make another session match.

#### Scenario: Deleted session is not found
- **WHEN** a session named "quokka" is deleted
- **THEN** a search for "quokka" returns no sessions and reports a total of 0

#### Scenario: New session does not inherit a deleted session's text
- **WHEN** the most recently created session, named "quokka", is deleted and a new session named "heron" is created
- **THEN** a search for "quokka" returns no sessions
- **AND** a search for "heron" returns only the new session

### Requirement: Session activity does not change search results
Adding messages, events or other activity to a session SHALL NOT change which searches return it.

#### Scenario: Messages do not affect matching
- **WHEN** 100 messages are added to a session named "quokka"
- **THEN** a search for "quokka" returns the session exactly once

### Requirement: Existing sessions stay searchable after upgrade
After a database is upgraded, every existing session SHALL be found by its current name, working directory, id and title, and text of sessions deleted or renamed before the upgrade SHALL NOT match.

#### Scenario: Stale search text is gone after upgrade
- **WHEN** a database in which a session was renamed from "zebrafish" to "quokka" and another session named "heron" was deleted is upgraded
- **THEN** a search for "quokka" returns the renamed session
- **AND** searches for "zebrafish" and "heron" return no sessions

### Requirement: Search failures are reported
A session search that fails in storage SHALL return an error to its caller. It SHALL NOT report the failure as an empty result.

#### Scenario: Storage failure is not an empty result
- **WHEN** a session search runs against a database whose search index cannot be read
- **THEN** the search returns a database error
