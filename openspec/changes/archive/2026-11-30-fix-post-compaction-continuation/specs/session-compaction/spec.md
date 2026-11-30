# Spec Delta

## ADDED Requirements

### Requirement: Context hooks see a request after a compaction as `after_compaction`
The context hook's `trigger` SHALL be `after_compaction` when the stored message the request follows is a compaction summary, ignoring notices and tool records stored after it. It SHALL be `after_tool_batch` when that message holds tool results, and `user_prompt` otherwise.

#### Scenario: First request after automatic compaction
- **WHEN** a run is compacted automatically and prepares its next request
- **THEN** the context hook receives `trigger = "after_compaction"`

#### Scenario: Request after tool results
- **WHEN** a request follows the results of a tool batch and a notice stored after them
- **THEN** the context hook receives `trigger = "after_tool_batch"`

#### Scenario: Request after a prompt following a compaction
- **WHEN** a session compacted with `/compact` receives a new prompt
- **THEN** the context hook receives `trigger = "user_prompt"`

### Requirement: Handoff summaries run the compaction hooks
A summary requested for a worktree ownership handoff SHALL be produced by the same steps as a compaction summary: `pre_compaction` runs first and can block or supply it, the summary is validated, the previous owner's active task is appended, and `post_compaction` can append to it. Both hooks SHALL receive `trigger = "handoff"`, the previous owner's session id, and one non-empty `turn_id`.

#### Scenario: Hook blocks a handoff summary
- **WHEN** a handoff requests a summary and a `pre_compaction` hook blocks with a reason
- **THEN** the handoff is refused with `summary_blocked` and that reason, and no session is created and ownership is unchanged

#### Scenario: Hook supplies a handoff summary
- **WHEN** a handoff requests a summary and a `pre_compaction` hook supplies a non-blank summary
- **THEN** no summary request is sent, and the successor starts with the hook's summary

#### Scenario: Post-compaction hook appends to a handoff summary
- **WHEN** a handoff summary is produced and a `post_compaction` hook returns additional context
- **THEN** the successor's seeded summary ends with that context, and `post_compaction` received `trigger = "handoff"`

#### Scenario: Active task in a handoff summary
- **WHEN** the previous owner has an active finite task and a handoff requests a summary
- **THEN** the seeded summary includes the active-task section

### Requirement: A current compaction summary is reused for a handoff
When a handoff requests a summary and the previous owner's latest compaction summary is followed only by notices or tool records, that summary SHALL be seeded without a summary request and without running the compaction hooks.

#### Scenario: Handoff right after a compaction
- **WHEN** the previous owner's history ends with a compaction summary followed by a continuation notice and a tool baseline, and a handoff requests a summary
- **THEN** the successor is seeded with that summary, no summary request is sent and no cost is recorded

#### Scenario: Work after the compaction
- **WHEN** the previous owner prompted the model after its latest compaction
- **THEN** a handoff that requests a summary produces a new summary through the compaction hooks
