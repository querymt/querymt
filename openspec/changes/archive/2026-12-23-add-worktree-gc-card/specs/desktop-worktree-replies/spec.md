# Spec Delta

## ADDED Requirements

### Requirement: Worktree collection reply is a report
A successful `/worktree gc` reply SHALL be shown as a report: a headline with the number of worktrees per outcome, leaving out outcomes with none, then one section per outcome with its count. Each worktree SHALL be listed once, with its full workspace ID in the code face and its lifecycle before the collection. Removed worktrees and those with a missing checkout SHALL show how many refs were kept; expired refs SHALL be listed by name.

#### Scenario: Collected worktrees by outcome
- **GIVEN** a `/worktree gc` reply with `dry_run` false, two entries with action `removed`, one `reconciled` and one `refs_pruned`
- **WHEN** the conversation shows it
- **THEN** the headline reads `Removed 2 · reconciled 1 · expired refs of 1`
- **AND** the sections `Removed` (2), `Checkout missing` (1) and `Refs expired` (1) are shown in that order
- **AND** no JSON text is shown

#### Scenario: Nothing to collect
- **GIVEN** a `/worktree gc` reply with an empty list of entries
- **WHEN** the conversation shows it
- **THEN** the report reads `Nothing to collect` and has no sections

### Requirement: Kept worktrees are grouped by reason
Worktrees a collection kept SHALL be shown in one section per reason, after the other outcomes. The section SHALL name the reason in words, also for a reason the app does not know. A kept worktree SHALL show the detail the agent gave. Sections whose reason needs the user's attention (`recovery_needed`, `check_failed`, `refused`) SHALL come first among them and be marked as warnings, not by colour alone.

#### Scenario: Kept worktrees by reason
- **GIVEN** a `/worktree gc` reply with kept entries, in this order: two with the reason `not_integrated` and one with `check_failed`, each with a `detail`
- **WHEN** the conversation shows it
- **THEN** a section `Kept: check failed` (1) with a warning icon comes before a section `Kept: not integrated` (2) without one
- **AND** each entry shows its detail

#### Scenario: Unknown reason for keeping
- **GIVEN** a `/worktree gc` reply with a kept entry whose reason is `on_hold`
- **WHEN** the conversation shows it
- **THEN** the entry is listed under `Kept: on hold`

#### Scenario: Kept but archived
- **GIVEN** a `/worktree gc` reply with `dry_run` false and a kept entry whose lifecycle was `ready` before and is `archived` after
- **WHEN** the conversation shows it
- **THEN** the entry says that the worktree is now archived

### Requirement: A dry run is told apart from a collection
A `/worktree gc` reply of a dry run SHALL be marked `dry run`, and its headline and lifecycle changes SHALL be worded as what would happen. The note of the reply SHALL be shown with the report.

#### Scenario: Dry run report
- **GIVEN** a `/worktree gc --dry-run` reply with `dry_run` true, a `note`, one entry with action `removed` and one kept entry that goes from `ready` to `archived`
- **WHEN** the conversation shows it
- **THEN** a `dry run` mark is shown and the headline reads `Would remove 1 · keep 1`
- **AND** the kept entry says that the worktree would be archived
- **AND** the note is shown

### Requirement: Large collection reports start collapsed
The sections of a collection report SHALL be open at first when it has at most 8 entries and collapsed otherwise. Clicking a section's heading SHALL open or close that section only. An open section SHALL list at most 20 worktrees, followed by a control that names how many more there are and shows them.

#### Scenario: Small report starts open
- **GIVEN** a `/worktree gc` reply with 8 entries
- **WHEN** the conversation shows it
- **THEN** the worktrees of every section are listed

#### Scenario: Opening one section of a large report
- **GIVEN** a `/worktree gc` reply with 30 entries with action `removed` and one kept entry, shown with every section collapsed
- **WHEN** the user clicks the heading of the `Removed` section
- **THEN** 20 removed worktrees are listed, followed by `10 more worktrees`
- **AND** the section of the kept entry stays collapsed

#### Scenario: Showing the rest of a section
- **GIVEN** an open section with 30 worktrees that lists 20
- **WHEN** the user clicks `10 more worktrees`
- **THEN** all 30 worktrees are listed

### Requirement: An uncountable collection reply stays JSON
A `/worktree gc` reply without a list of entries, or with an entry whose action the app does not know, SHALL be shown as coloured, indented JSON, so that no worktree is left out of a report.

#### Scenario: Unknown collection action
- **GIVEN** a `/worktree gc` reply with one entry `removed` and one whose action is `quarantined`
- **WHEN** the conversation shows it
- **THEN** the whole reply is shown indented with JSON colours and no report is shown
