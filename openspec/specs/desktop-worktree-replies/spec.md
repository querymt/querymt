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
