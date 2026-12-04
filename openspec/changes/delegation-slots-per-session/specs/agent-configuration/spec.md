## MODIFIED Requirements

### Requirement: Delegation limits, verification and summary are configured under the agent
`[agent.delegation]` SHALL accept `max_parallel` (integer of at least 1, default 5; delegations one parent session may run at once), `verification` (boolean, default false) and `summary` (a table with the keys of `[quorum.delegation_summary]`; default absent, meaning no planning summary). An invalid value SHALL be a load error naming the key.

#### Scenario: Delegation settings accept valid values
- **WHEN** `[agent.delegation]` sets `wait_policy = "all"`, `wait_timeout_secs = 0`, `cancel_grace_secs = 10`, `max_parallel = 2` and `verification = true`, and `[agent.delegation.summary]` sets a provider and model
- **THEN** the configuration loads with exactly those values

#### Scenario: Zero parallel delegations is rejected
- **WHEN** `[agent.delegation]` sets `max_parallel = 0`
- **THEN** loading fails with an error naming `max_parallel`

#### Scenario: Deprecated quorum parallel limit applies per session
- **WHEN** a `[quorum]` configuration sets `max_parallel_delegations = 1` and two of its sessions each request a delegation
- **THEN** both delegations execute at the same time
