# Spec Delta

## ADDED Requirements

### Requirement: The planning brief reuses a current compaction summary
When a planning summary is configured and the delegating session's latest compaction summary is followed only by notices, tool records, and the assistant message that calls `delegate`, the delegate's planning brief SHALL be that summary, and no summary request SHALL be sent. Otherwise the brief SHALL be produced as before.

#### Scenario: Delegation right after the delegator compacted
- **WHEN** the delegating session was compacted, then stored a continuation notice and a tool baseline, and its next reply calls `delegate`
- **THEN** the delegate's planning brief is the compaction summary, no summary request is sent and no summary cost is recorded

#### Scenario: Delegator worked after its compaction
- **WHEN** the delegating session received tool results after its latest compaction and then calls `delegate`
- **THEN** the planning brief is produced from its history as before
