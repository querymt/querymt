# Spec Delta

## Purpose

Defines what the embedded `coder-team` profile provides: its roster, the settings of each member, the way its members report and decide, and the guards that keep long unattended runs moving.

## ADDED Requirements

### Requirement: The coder-team roster includes an arbiter
The `coder-team` profile SHALL configure the delegates `coder` (isolated), `reviewer` (isolated), `arbiter` (shared) and `explorer` (shared). The `arbiter` and `explorer` SHALL have no tool that edits files or runs commands: no `edit`, `multiedit`, `write_file`, `replace_symbol`, `delete_file` or `shell`.

#### Scenario: Coder team roster and isolation
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** its delegates are `coder` isolated, `reviewer` isolated, `arbiter` shared and `explorer` shared, in that order

#### Scenario: Arbiter has no editing or shell tool
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the `arbiter` delegate's tools contain none of `edit`, `multiedit`, `write_file`, `replace_symbol`, `delete_file` or `shell`
- **AND** the profile builds into a runtime without a tool validation error

### Requirement: The orchestrator runs in build mode with a read-only tool list
The `coder-team` orchestrator SHALL start in `build` mode. Its tools SHALL include `delegate`, `accept_delegation_result`, `question`, `todowrite` and `todoread`, and SHALL include no tool that edits files or runs commands.

#### Scenario: Orchestrator mode and tools
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the agent's mode is `build`
- **AND** its tools include `delegate` and `accept_delegation_result` and none of `edit`, `multiedit`, `write_file`, `replace_symbol`, `delete_file` or `shell`

### Requirement: Coder-team context thresholds
The `coder-team` profile SHALL set the `context` middleware thresholds (warn, compact, in percent of the model's context window) to 25 and 30 for the orchestrator, 15 and 25 for `coder` and `reviewer`, and 30 and 40 for `arbiter`. The orchestrator's prompt cache lifetime SHALL be 3600 seconds.

#### Scenario: Thresholds per member
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's context middleware has `warn_at_percent = 25` and `compact_at_percent = 30`
- **AND** `coder` and `reviewer` have 15 and 25, and `arbiter` has 30 and 40

#### Scenario: Orchestrator cache lifetime
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's `[agent.execution.prompt_cache] ttl_secs` is 3600

### Requirement: Reviewer verdicts route decisions to the arbiter
The reviewer's prompt SHALL require its final reply to end with `VERDICT: PASS`, or with `VERDICT: FAIL` followed by one line per reason, each `NEEDS-CODER: <work>` or `NEEDS-DECISION: DEV-<n> <options and the recommended option>`. The reviewer SHALL NOT address the user directly. `VERDICT: PASS` SHALL require that no ledger entry of the change is open.

#### Scenario: Reviewer prompt names the verdict lines
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the reviewer's resolved system prompt contains `VERDICT: PASS`, `VERDICT: FAIL`, `NEEDS-CODER:` and `NEEDS-DECISION:`
- **AND** it does not contain `NEEDS-USER:`

### Requirement: The arbiter rules within bounded authority
The arbiter's prompt SHALL let it choose among the options a review gave and amend `tasks.md`. It SHALL escalate any entry whose ruling would change a requirement in the change's specs or a decision in `design.md`, a public API, a wire shape or user-visible error text, or a test assertion or test name. It SHALL also escalate any entry it cannot decide from the plan and the code.

#### Scenario: Arbiter prompt states its authority and escalation
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the arbiter's resolved system prompt names `RULING DEV-` and `ESCALATE DEV-` as its reply lines
- **AND** it lists specs requirements, design decisions, public API, wire shapes, error text, test assertions and test names as what it escalates

### Requirement: Only escalations reach the user, in one batch
The orchestrator's prompt SHALL send every `NEEDS-DECISION` entry to the arbiter before asking the user. It SHALL ask the user only about `ESCALATE` entries, with one `question` call per batch. Each question SHALL carry the options, a recommended option and the reason the arbiter escalated.

#### Scenario: Orchestrator prompt routes decisions through the arbiter
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's resolved system prompt instructs it to delegate `NEEDS-DECISION` entries to `arbiter`
- **AND** to ask the user only about `ESCALATE` entries, in one `question` call per batch

### Requirement: Deviation entries name who decides
The coder's prompt SHALL define a deviation entry with the fields `Ref`, `Planned`, `Implemented`, `Why`, `Decision` (`reviewer`, `arbiter` or `user`) and `Status`, and limit an entry to about 150 words. Prompts SHALL say that dates and commit ids written to the ledger come from tool output. The reviewer's prompt SHALL move closed entries to `deviations-archive.md` at the end of its round.

#### Scenario: Ledger format in the prompts
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the coder's resolved system prompt defines the `Decision:` field and the word limit and does not contain `Contradicts a requirement`
- **AND** the reviewer's resolved system prompt names `deviations-archive.md`

### Requirement: In-place shell edits are blocked for coder and reviewer
The `coder` and `reviewer` delegates SHALL have a `pre_tool_use` hook on `shell` that blocks a command which edits files in place: `sed` with `-i`, `perl` with `-i` or `-pi`, or a `python`, `python3`, `ruby` or `node` inline program that writes a file. The block reason SHALL name `edit`, `multiedit`, `replace_symbol` and `ast-grep`. Other commands SHALL run.

#### Scenario: sed in place is blocked
- **WHEN** the coder calls `shell` with `sed -i '' 's/a/b/' src/lib.rs`
- **THEN** the call does not run and its result is the block reason naming `edit`, `multiedit`, `replace_symbol` and `ast-grep`

#### Scenario: Inline Python file write is blocked
- **WHEN** the reviewer calls `shell` with a `python3 -c` or heredoc program that calls `write_text(` or opens a file for writing
- **THEN** the call does not run and its result is the block reason

#### Scenario: Build and read commands run
- **WHEN** the coder calls `shell` with `cargo check -p foo`, `sed -n '1,20p' src/lib.rs` or `git status`
- **THEN** the hook does not block the call

### Requirement: Search tools refuse the filesystem root
Every `coder-team` member that has `search_text` or `glob` SHALL have a `pre_tool_use` hook that blocks a call whose `path` is `/` or the user's home directory, with a reason telling it to search the checkout.

#### Scenario: Search from the root is blocked
- **WHEN** a coder calls `search_text` with `path` `/`
- **THEN** the call does not run and its result tells it to search inside the checkout

#### Scenario: Search inside the checkout runs
- **WHEN** a coder calls `search_text` with `path` `crates`
- **THEN** the hook does not block the call

### Requirement: The orchestrator ends every run with a status line
The orchestrator's prompt SHALL require its final reply of a run to contain one line `STATUS: DONE`, `STATUS: WAITING-USER` or `STATUS: BLOCKED <reason>`. A `stop` hook on the orchestrator SHALL continue the turn when the final reply contains none of them. The profile SHALL allow 3 stop-hook continuations per turn.

#### Scenario: Run ends without a status line
- **WHEN** the orchestrator's turn ends with a reply that contains no `STATUS:` line
- **THEN** the stop hook asks for one more step with a reminder to finish the round or state its status

#### Scenario: Run ends with a status line
- **WHEN** the orchestrator's turn ends with a reply containing `STATUS: WAITING-USER`
- **THEN** the stop hook lets the turn end

### Requirement: Rounds reuse the worktree and skip redundant checks
The orchestrator's prompt SHALL hand decisions to the next delegate in the same worktree (`handoff_from` the worktree's delegation). It SHALL merge first only when a task group is done or the next step moves files. The coder's and reviewer's prompts SHALL define the check tiers: changed packages while building, the full list once per coder round, and no build or external review in a records-only round.

#### Scenario: Prompts state worktree reuse and check tiers
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's resolved system prompt states that decisions go to the next delegate with `handoff_from` the worktree's delegation
- **AND** the coder's and reviewer's resolved system prompts name the three check tiers and the records-only rule
