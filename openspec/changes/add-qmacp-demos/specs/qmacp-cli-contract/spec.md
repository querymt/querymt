## ADDED Requirements

### Requirement: Prompt can reopen an existing session with an absolute cwd

`qmacp prompt --cwd PATH SESSION TEXT` SHALL accept an absolute path on the agent host. For direct delivery it SHALL pass that path unchanged to each advertised `session/resume` or `session/load` attempt and send `session/prompt` on the same connection only after a successful open. Omitting `--cwd` SHALL keep the empty cwd used to reopen QueryMT sessions. Queue and steer SHALL continue to skip reopening.

#### Scenario: Prompt reopens a load-only session with an absolute cwd
- **WHEN** a fresh process runs `qmacp prompt --cwd /lab/a s1 hi` against an agent that advertises only load, requires an absolute cwd and accepts the prompt
- **THEN** the agent receives `session/load` for `s1` with cwd `/lab/a`, then `session/prompt` for `s1` on that connection, and qmacp prints `done` and exits 0

#### Scenario: Prompt reopens a resumable session with an absolute cwd
- **WHEN** a fresh process runs `qmacp prompt --cwd /lab/b s2 hi` against an agent that advertises resume, requires an absolute cwd and accepts the prompt
- **THEN** the first open request is `session/resume` for `s2` with cwd `/lab/b`, any fallback `session/load` uses the same cwd, and qmacp prompts `s2` on that connection and exits 0

#### Scenario: Prompt keeps the stored QueryMT cwd
- **WHEN** a fresh process runs `qmacp prompt s1 hi` for an idle QueryMT session from a different directory
- **THEN** qmacp sends an empty cwd on reopen and the prompt runs in the session's stored directory, not the caller's directory

### Requirement: Existing prompt cwd respects input and capability checks

An existing-session prompt SHALL reject a non-absolute `--cwd` and a creation-only `--profile` as usage errors. An explicit cwd SHALL NOT bypass the advertised session opening capabilities.

#### Scenario: Prompt rejects a relative reopening cwd
- **WHEN** a user runs `qmacp prompt --cwd relative s1 hi` directly or in an `exec` batch
- **THEN** qmacp exits 1 with `kind: "usage"` before opening or prompting the session or executing any earlier command in the batch

#### Scenario: Prompt rejects a profile when reopening
- **WHEN** a user runs `qmacp prompt --cwd /lab/a --profile beta s1 hi`
- **THEN** qmacp exits 1 with `kind: "usage"` and sends no session request

#### Scenario: Prompt with cwd cannot reopen an unsupported session
- **WHEN** a user runs `qmacp prompt --cwd /lab/a s1 hi` for direct delivery against an agent advertising neither resume nor load
- **THEN** qmacp exits 3 with `kind: "unsupported"` and sends no `session/resume`, `session/load` or `session/prompt`
