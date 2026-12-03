# Spec Delta

## MODIFIED Requirements

### Requirement: Delegation wait settings are configured under the agent
`[agent.delegation]` SHALL accept `wait_policy` (`"any"` or `"all"`, default `"any"`), `wait_timeout_secs` (non-negative integer, seconds, default 600; the longest a running delegate may stay silent before its delegation is cancelled; 0 means no limit) and `cancel_grace_secs` (non-negative integer, seconds, default 5). They SHALL apply to the root agent's delegations. An unknown key in the table or an invalid value SHALL be a load error naming the key.

#### Scenario: Delegation settings default when omitted
- **WHEN** an `[agent]` configuration has no `[agent.delegation]` table
- **THEN** the configuration loads with `wait_policy = "any"`, `wait_timeout_secs = 600`, `cancel_grace_secs = 5`, `max_parallel = 5`, `verification = false` and no summary

#### Scenario: Invalid delegation settings are rejected
- **WHEN** `[agent.delegation]` sets `wait_policy = "first"`, or a negative `wait_timeout_secs`, or a key that is not a delegation setting
- **THEN** loading fails with an error naming the offending key

#### Scenario: Deprecated quorum wait timeout keeps mapping
- **WHEN** a `[quorum]` configuration omits `delegation_wait_timeout_secs`, or sets it to 300
- **THEN** the root agent's delegations use `wait_timeout_secs = 600`, or 300 respectively
