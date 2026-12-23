# Spec Delta

## Purpose

Defines what the embedded `coder-team` profile provides: its roster, the settings of each member, the way its members report and decide, and the rules that keep long unattended runs moving.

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

### Requirement: The arbiter rules in the reviewed worktree
The orchestrator's prompt SHALL delegate to the arbiter with `handoff_from` the worktree's delegation, so the arbiter reads the reviewed code and the open ledger entries. The arbiter's prompt SHALL make it reply `BLOCKED` without ruling when the entries or the code they name are missing from its checkout.

#### Scenario: Prompts bind a ruling to the reviewed worktree
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's resolved system prompt sends `NEEDS-DECISION` entries to the arbiter with `handoff_from` the worktree's delegation
- **AND** the arbiter's resolved system prompt says to reply `BLOCKED` when it does not see the reviewed work

#### Scenario: Handoff to a shared member
- **WHEN** a delegate configured as `shared` is delegated to with `handoff_from` an isolated delegation
- **THEN** it runs in that delegation's worktree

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

### Requirement: Editing rules are in the prompts
The `coder-team` profile SHALL declare no hooks, for the orchestrator or for a delegate. The coder's and the reviewer's prompts SHALL tell them to edit with `edit`, `multiedit`, `write_file` or `replace_symbol`, or with `ast-grep` when it is installed, and not to edit source files in place from the shell.

#### Scenario: Profile declares no hooks
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** neither the orchestrator nor any delegate has an active hook

#### Scenario: Prompts say how to edit
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the coder's and the reviewer's resolved system prompts name `edit`, `multiedit` and `replace_symbol`, and name `sed -i` as an edit to avoid

#### Scenario: ast-grep is offered only when installed
- **WHEN** a coder or reviewer session starts on a machine without `ast-grep`
- **THEN** its rendered system prompt does not tell it to edit with `ast-grep`

### Requirement: The review does not depend on CodeRabbit
The reviewer's prompt SHALL have it read the whole diff itself. It SHALL name CodeRabbit only when the `coderabbit` command is installed and the reviewer's `coderabbit` variable (`QMT_CODERABBIT`, default `auto`) does not turn it off. It SHALL then have the reviewer run CodeRabbit only when it is logged in, never log in, install it or spend credits, and never fail or block a review because CodeRabbit was skipped or failed.

#### Scenario: CodeRabbit is not installed or turned off
- **WHEN** a reviewer session starts without the `coderabbit` command, or with `QMT_CODERABBIT=off`
- **THEN** its rendered system prompt does not mention CodeRabbit and still has it read the whole diff

#### Scenario: CodeRabbit is installed
- **WHEN** a reviewer session starts with the `coderabbit` command installed and `QMT_CODERABBIT` unset
- **THEN** its rendered system prompt has it check the login before it runs `coderabbit review`

### Requirement: The orchestrator ends every run with a status line
The orchestrator's prompt SHALL require its final reply of a run to contain one line `STATUS: DONE`, `STATUS: WAITING-USER` or `STATUS: BLOCKED <reason>`.

#### Scenario: Orchestrator prompt names the status lines
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's resolved system prompt contains `STATUS: DONE`, `STATUS: WAITING-USER` and `STATUS: BLOCKED`

### Requirement: Rounds reuse the worktree and skip redundant checks
The orchestrator's prompt SHALL hand decisions to the next delegate in the same worktree (`handoff_from` the worktree's delegation). It SHALL merge first only when a task group is done or the next step moves files. The coder's and reviewer's prompts SHALL define the check tiers: changed packages while building, the full list once per coder round, and no build or external review in a records-only round.

#### Scenario: Prompts state worktree reuse and check tiers
- **WHEN** the embedded `coder-team` profile is loaded
- **THEN** the orchestrator's resolved system prompt states that decisions go to the next delegate with `handoff_from` the worktree's delegation
- **AND** the coder's and reviewer's resolved system prompts name the three check tiers and the records-only rule

### Requirement: Check results are reused only for the same code
The coder's prompt SHALL have it report its check results with the tree id of its worktree, which covers uncommitted and new files and leaves out `openspec/changes`. The reviewer's prompt SHALL have it reuse the results only when its worktree has that id, and otherwise run the full list, except in a records-only round.

#### Scenario: Code changed after the checks
- **WHEN** a file outside `openspec/changes` is edited or added after the coder took the tree id, without a commit
- **THEN** the command in the reviewer's prompt prints a different id

#### Scenario: Only records changed after the checks
- **WHEN** only files under `openspec/changes` changed after the coder took the tree id
- **THEN** the command in the reviewer's prompt prints the same id
