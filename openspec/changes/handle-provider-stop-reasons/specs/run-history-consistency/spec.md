# Spec Delta

## ADDED Requirements

### Requirement: A declined turn is left out of later requests
A turn whose last model reply was declined SHALL NOT be part of any later model or compaction request, from its prompt up to the next prompt or compaction. The stored messages SHALL stay, for the transcript and for undo. A compaction the turn continued from SHALL be kept.

#### Scenario: Prompt after a refusal
- **WHEN** a session has an answered prompt, then a prompt that used tools and was declined, and the user sends a third prompt
- **THEN** the next request holds the first prompt with its reply and the third prompt, and nothing of the declined turn

#### Scenario: Refusal after a delegation
- **WHEN** a prompt's turn delegates, receives the delegate's result and is then declined, and the user sends another prompt
- **THEN** the next request holds neither the declined prompt, nor the `delegate` call, nor the delegate's result

#### Scenario: Session refused before this change
- **WHEN** a stored session ends with several declined turns and the user sends a prompt
- **THEN** the request holds none of the declined turns

#### Scenario: Undo of a declined turn
- **WHEN** the user undoes a declined prompt whose turn wrote a file
- **THEN** the file change is reverted

### Requirement: Files a declined turn changed are named
When a declined turn changed files and a snapshot recorded them, later requests SHALL hold a notice in the turn's place that names up to 20 of the files and the number of the others. The notice SHALL NOT be stored.

#### Scenario: Declined turn that wrote a file
- **WHEN** a declined turn wrote `step-1.txt` and the user sends another prompt
- **THEN** the next request says that an earlier request was declined and that `step-1.txt` is still changed
