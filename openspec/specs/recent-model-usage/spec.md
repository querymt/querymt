# recent-model-usage Specification

## Purpose

Defines the report of recently used models per workspace directory: which provider and model pairs it lists, in what order, and the last-used time and use count each carries.

## Requirements

### Requirement: Recent models are reported per workspace
For each workspace directory, QueryMT SHALL report the provider and model pairs selected in that directory's sessions, most recently selected first, limited to the requested number of pairs per directory. Sessions without a working directory SHALL form their own group.

#### Scenario: Pairs are ordered by latest selection
- **WHEN** sessions in one directory selected model A, then model B, then model A again, and the report is requested with a limit of 10
- **THEN** that directory lists model A first and model B second

#### Scenario: Limit applies per workspace
- **WHEN** sessions in one directory selected three different models and the report is requested with a limit of 2
- **THEN** that directory lists the two most recently selected models

#### Scenario: No selections yields an empty report
- **WHEN** no session has selected a model
- **THEN** the report lists no directories

### Requirement: Each pair carries its last-used time and use count
Each reported pair SHALL carry the time of its most recent selection in that directory, as recorded when the selection happened, and the number of times it was selected there.

#### Scenario: Last-used time is the selection time
- **WHEN** a session selects a model and the report is requested immediately afterwards
- **THEN** that pair's last-used time is within 5 seconds of the current time

#### Scenario: Use count counts selections
- **WHEN** sessions in one directory selected the same provider and model three times
- **THEN** that pair is listed once with a use count of 3

### Requirement: Recent models of deleted sessions are not reported
Model selections made in a session that has been deleted SHALL NOT appear in the report.

#### Scenario: Deleted session's selection disappears
- **WHEN** the only session that selected a model is deleted
- **THEN** the report no longer lists that provider and model pair
