# Spec Delta

## ADDED Requirements

### Requirement: Delegates accept their own hooks
A `[[delegates]]` entry SHALL accept the optional table `hooks`, with the same keys and validation as `[agent.hooks]`. The default SHALL be no hooks. An invalid entry (unknown event, invalid matcher regex, empty command) SHALL be a load error naming the delegate. A delegate SHALL NOT run the root's `[agent.hooks]`.

#### Scenario: Delegate hooks load
- **WHEN** a `[[delegates]]` entry `coder` has `[[delegates.hooks.pre_tool_use]]` with matcher `^shell$` and one command hook
- **THEN** the configuration loads

#### Scenario: Invalid delegate hook is rejected
- **WHEN** a `[[delegates]]` entry `coder` has a `pre_tool_use` matcher `(` that is not a valid regex
- **THEN** loading fails with an error naming `coder` and the matcher

#### Scenario: Delegate without hooks runs none
- **WHEN** `[agent.hooks]` blocks every `shell` call and the delegate `explorer` declares no `hooks`
- **THEN** a `shell` call in an `explorer` session is not blocked by a hook

### Requirement: A delegate's sessions run its hooks
Every session of a delegate with `hooks` SHALL run those hooks for the events they name, with the same inputs, outputs and failure behaviour as the root's hooks. This SHALL hold for isolated and shared delegations and for a delegation by worktree handoff. Hook commands SHALL run in the delegate session's working directory.

#### Scenario: Delegate pre_tool_use hook blocks a call
- **WHEN** the delegate `coder` has a `pre_tool_use` hook on `shell` that blocks every command, and a delegation to `coder` calls `shell`
- **THEN** the command does not run and the tool result carries the hook's reason

#### Scenario: Hook runs in the delegate's worktree
- **WHEN** the isolated delegate `coder` has a `pre_tool_use` hook that prints its working directory into its reason and blocks
- **THEN** the reason names the delegate's worktree checkout, not the parent's checkout

#### Scenario: Handoff delegate runs its own hooks
- **WHEN** `reviewer` has a `pre_tool_use` hook on `shell` that blocks, `coder` has none, and a delegation to `reviewer` with `handoff_from` the coder's delegation calls `shell`
- **THEN** the command does not run
