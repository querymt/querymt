# desktop-worktree-replies Specification

## Purpose

Presents the replies of native `/worktree` commands in the QueryMT Desktop transcript (desktop and web builds) as structured cards: workspaces, their state, results and outcomes. The agent's JSON is not shown as text.

## Requirements

### Requirement: Worktree list reply is a table
A successful `/worktree list` reply SHALL be shown as a table with one row per workspace and the columns branch, lifecycle, project and owner session. The owner session SHALL be shortened, with the full ID in a tooltip. A reply without workspaces SHALL show `No worktrees`.

#### Scenario: Two workspaces
- **GIVEN** a `/worktree list` reply with two workspaces on branches `qmt/a` (lifecycle `ready`) and `qmt/b` (lifecycle `archived`) of project `querymt`
- **WHEN** the conversation shows it
- **THEN** a table lists `qmt/a`, `ready`, `querymt` and `qmt/b`, `archived`, `querymt`
- **AND** no JSON text is shown

#### Scenario: No workspaces
- **GIVEN** a `/worktree list` reply with an empty workspace list
- **WHEN** the conversation shows it
- **THEN** the command output reads `No worktrees`

### Requirement: Worktree status reply shows state and files
A successful `/worktree status` reply SHALL show:
- the branch, lifecycle and checkout path;
- badges for dirty or clean, registered or not, and a missing checkout;
- the branch head as a short commit hash and the count of unique commits;
- the uncommitted and untracked files as file lists, each omitted when empty.

#### Scenario: Dirty worktree
- **GIVEN** a `/worktree status` reply with `dirty` true, two uncommitted files and no untracked files
- **WHEN** the conversation shows it
- **THEN** it shows a `dirty` badge, the two uncommitted files under `Uncommitted`, and no `Untracked` list

#### Scenario: Clean worktree
- **GIVEN** a `/worktree status` reply with `dirty` false and `clean_for_removal` true
- **WHEN** the conversation shows it
- **THEN** it shows a `clean` badge

### Requirement: Worktree result, publish and merge replies show commits and changes
A successful `/worktree result`, `publish` or `merge` reply SHALL show:
- each result's commits as short hashes and its capture time;
- its changed paths with a badge for the kind of change;
- for a merge, the outcome and the receiving branch.

An integration warning, a review error, or a baseline that includes uncommitted edits SHALL be shown as a warning.

#### Scenario: Result with changes
- **GIVEN** a `/worktree result` reply with one result whose changed paths are `src/a.rs` (kind `modified`) and `src/b.rs` (kind `added`)
- **WHEN** the conversation shows it
- **THEN** it lists `src/a.rs` with a `modified` badge and `src/b.rs` with an `added` badge, and the result commit as a short hash

#### Scenario: Integration warning
- **GIVEN** a `/worktree publish` reply with an `integration_warning`
- **WHEN** the conversation shows it
- **THEN** the warning text is shown as a warning above the result

#### Scenario: Merge outcome
- **GIVEN** a `/worktree merge` reply with outcome `merged` and commit `0123456789abcdef`
- **WHEN** the conversation shows it
- **THEN** it shows `merged` and the commit `0123456`

### Requirement: Other worktree replies are summarised
A successful reply to `/worktree create`, `handoff`, `archive`, `remove` or `recover` SHALL be shown as labelled values of its top-level scalar fields. Lists of strings SHALL be shown as lists, and IDs and paths SHALL be shown in the code face.

#### Scenario: Remove reply
- **GIVEN** a `/worktree remove` reply with `checkout_removed` true and `removed_branch` `qmt/a`
- **WHEN** the conversation shows it
- **THEN** it shows the rows `Checkout removed` `true` and `Removed branch` `qmt/a`

### Requirement: Unrecognised worktree replies fall back to JSON
A worktree reply that is not JSON, or does not have the fields its command's card needs, SHALL be shown as coloured, indented JSON when it is JSON, and as text otherwise. A refused or failed reply SHALL be shown as its message text on a failed row, as before.

#### Scenario: Unknown subcommand reply
- **GIVEN** a `/worktree frobnicate` reply that is the JSON object `{"x": 1}`
- **WHEN** the conversation shows it
- **THEN** it shows `{"x": 1}` indented with JSON colours

#### Scenario: Refused command keeps its message
- **GIVEN** a `/worktree archive` reply refused with the code `owner_active` and the text `Owner is busy.`
- **WHEN** the conversation shows it
- **THEN** the row is marked failed and `Owner is busy.` is shown under it

### Requirement: Copy keeps the reply text
The copy button of a worktree reply SHALL copy the reply text the agent sent, indented when it is JSON, whatever card shows it.

#### Scenario: Copy a status card
- **GIVEN** a `/worktree status` reply shown as a card
- **WHEN** the user copies the reply
- **THEN** the clipboard holds the reply's JSON, indented

### Requirement: Replayed replies use the same card
A durable worktree reply replayed when a session loads SHALL be shown with the same card it had live.

#### Scenario: Publish after reload
- **GIVEN** a session in which `/worktree publish` succeeded
- **WHEN** the user reopens the session
- **THEN** the publish reply is shown with the same commits, changed paths and warnings as live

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
