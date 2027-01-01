# Side-question accounting

## ADDED Requirements

### Requirement: Temporary questions count independently

Each dispatched side question SHALL have its own attributable attempt and auxiliary cycle in the initiating session. Record available usage and applicable cost once under existing accounting rules, including trailing usage, partial failure and cancellation. Do not count it as a main step, change the foreground cycle or context occupancy, or include content in accounting. A pre-dispatch rejection incurs no provider usage.

#### Scenario: Count a concurrent answer once
- **WHEN** a side question completes with usage while an ordinary turn is in progress and the session is reloaded
- **THEN** total session accounting includes both attempts exactly once, including usage reported after the answer, without replacing the foreground measurement or broadening main-request token telemetry
- **AND** earlier readers can decode the durable accounting records and continue the session

#### Scenario: Settle interruption without inventing usage
- **WHEN** an accepted question fails or is cancelled after dispatch, with partial or missing usage
- **THEN** reported usage remains attributable, missing usage remains explicit and no question or answer is stored
- **AND** a rejected submission does not start a paid attempt
