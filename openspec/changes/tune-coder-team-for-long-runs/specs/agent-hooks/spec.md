# Spec Delta

## Purpose

Defines what a hook command receives as input for each hook event, so hook scripts can decide from the input alone without reading session storage.

## ADDED Requirements

### Requirement: The stop hook input carries the final reply
The `stop` hook command input SHALL carry `last_assistant_message`, a string with the text of the assistant reply that ended the turn: its text parts joined in order, without reasoning or tool calls. When the reply has no text, the value SHALL be an empty string, never the text of an earlier reply. The field SHALL be present for both `stop_reason` values, `EndTurn` and `ModelTokenLimit`.

#### Scenario: Stop input carries the reply text
- **WHEN** a turn ends with the assistant reply "Merged 3.1. STATUS: DONE" and a `stop` hook is configured
- **THEN** the hook's input has `last_assistant_message` equal to "Merged 3.1. STATUS: DONE"

#### Scenario: Reply without text
- **WHEN** a turn ends with an assistant reply that has no text part
- **THEN** the hook's input has `last_assistant_message` equal to ""

#### Scenario: Reply cut off while reasoning
- **WHEN** a turn ends with `stop_reason` `ModelTokenLimit` after a reply that holds only reasoning, and the session has an older reply "STATUS: DONE"
- **THEN** the hook's input has `last_assistant_message` equal to ""

#### Scenario: Reply cut off by the token limit
- **WHEN** a turn ends with `stop_reason` `ModelTokenLimit` after a partial reply "Working on"
- **THEN** the hook's input has `last_assistant_message` equal to "Working on"

#### Scenario: Stop input schema names the field
- **WHEN** the generated `stop.command.input` JSON schema is read
- **THEN** it lists `last_assistant_message` as a required string property
