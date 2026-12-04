# Spec Delta

## ADDED Requirements

### Requirement: Delegates accept a repository knowledge delivery override
A `[[delegates]]` entry SHALL accept the optional table `repository_knowledge`, whose only key is the optional table `delivery`. `delivery` SHALL accept `orientation` (boolean), `index_context` (boolean), `max_cards`, `max_tokens` and `max_bytes` (non-negative integers), all optional. An absent key SHALL take the value of the profile's `[agent.repository_knowledge.delivery]` (`[quorum.repository_knowledge.delivery]` in a `[quorum]` configuration). The default SHALL be no override.

#### Scenario: Delegate without a delivery override inherits the profile's delivery settings
- **WHEN** `[agent.repository_knowledge.delivery]` sets `orientation = true` and `max_cards = 3`, and the `[[delegates]]` entry `coder` has no `repository_knowledge` table
- **THEN** the configuration loads
- **AND** the effective delivery settings of `coder` are `orientation = true`, `index_context = false`, `max_cards = 3`, `max_tokens = 600` and `max_bytes = 4096`

#### Scenario: Delegate delivery override replaces only the keys it sets
- **WHEN** `[agent.repository_knowledge.delivery]` sets `orientation = true`, `index_context = true` and `max_cards = 2`, and the entry `explorer` has `[delegates.repository_knowledge.delivery]` with `index_context = false` and `max_cards = 1`
- **THEN** the effective delivery settings of `explorer` are `orientation = true`, `index_context = false`, `max_cards = 1`, `max_tokens = 600` and `max_bytes = 4096`
- **AND** the effective delivery settings of the root agent are unchanged

#### Scenario: Quorum delegate inherits the quorum's delivery settings
- **WHEN** a `[quorum]` configuration sets `[quorum.repository_knowledge.delivery] orientation = true`, and its delegate `explorer` has `[delegates.repository_knowledge.delivery]` with `max_cards = 1`
- **THEN** the effective delivery settings of `explorer` are `orientation = true` and `max_cards = 1`

### Requirement: Delegate delivery overrides are bounded and validated
In `[delegates.repository_knowledge.delivery]`, `max_cards` SHALL be capped at 4 cards, `max_tokens` at 2000 estimated tokens and `max_bytes` at 16384 bytes, each per turn; a larger value SHALL be lowered to its cap. An unknown key in `[delegates.repository_knowledge]` or in its `delivery` table, a value of the wrong type, or a negative integer SHALL be a load error naming the key.

#### Scenario: Delivery override above the caps is lowered to the caps
- **WHEN** a delegate sets `[delegates.repository_knowledge.delivery]` with `max_cards = 10`, `max_tokens = 5000` and `max_bytes = 100000`
- **THEN** the configuration loads
- **AND** the delegate's effective limits are 4 cards, 2000 estimated tokens and 16384 bytes

#### Scenario: Unknown delegate repository knowledge key is rejected
- **WHEN** a delegate sets `[delegates.repository_knowledge] enabled = false`, or `[delegates.repository_knowledge.delivery] cards = 1`
- **THEN** loading fails with an error naming `enabled`, or `cards` respectively

#### Scenario: Invalid delivery override value is rejected
- **WHEN** a delegate sets `[delegates.repository_knowledge.delivery]` with `orientation = "yes"`, or with `max_cards = -1`
- **THEN** loading fails with an error naming `orientation`, or `max_cards` respectively
