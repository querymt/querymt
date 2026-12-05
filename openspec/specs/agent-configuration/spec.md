# agent-configuration Specification

## Purpose

Defines how an agent's initial mode and middleware entries become runtime settings, identically for single agents, quorum planners and quorum delegates, and guarantees that invalid values fail the build instead of being ignored.

## Requirements

### Requirement: Initial session mode is a typed agent setting
`[agent]`, `[planner]` and each `[[delegates]]` entry SHALL accept a `mode` key with value `build`, `plan` or `review`, defaulting to `build`. New sessions of that agent SHALL start in the configured mode. An unknown value MUST fail the config load with an error naming the field.

#### Scenario: Single agent starts in plan
- **WHEN** `[agent] mode = "plan"` and a new session is created
- **THEN** the session's mode is `plan`

#### Scenario: Delegate starts in review
- **WHEN** a delegate sets `mode = "review"` and the planner delegates to it
- **THEN** the delegate's session starts in `review`

#### Scenario: Mode typo in a quorum
- **WHEN** a quorum planner or delegate sets `mode = "plna"`
- **THEN** loading fails with an error naming the `mode` field and the valid values

### Requirement: Agent mode middleware only configures reminders
The `agent_mode` middleware entry SHALL configure mode reminders only and MUST reject unknown keys, including the former `default` key.

#### Scenario: Leftover default key
- **WHEN** an `agent_mode` middleware entry sets `default = "plan"`
- **THEN** building the agent fails with an error naming the unknown `default` key

### Requirement: Middleware errors fail the build
Building a single agent, quorum planner or quorum delegate SHALL fail when a configured middleware entry has an unknown type or invalid configuration. A middleware entry that is explicitly turned off by its own configuration SHALL be skipped without error. No failure MAY be skipped based on the text of its error message.

#### Scenario: Invalid delegate middleware
- **WHEN** a quorum delegate configures a `limits` middleware with an invalid value
- **THEN** building the quorum fails with an error naming the delegate and the middleware

#### Scenario: Middleware turned off
- **WHEN** a `context` middleware entry is configured with its enable flag off
- **THEN** the agent builds and that middleware is not installed

#### Scenario: Same behavior for single agent and quorum
- **WHEN** the same invalid middleware entry is used in a single-agent config and in a quorum planner config
- **THEN** both builds fail with the same error

### Requirement: Selecting the profile's model keeps the profile's parameters
When a model selection changes the session's provider/model binding to the profile's provider and model exactly, the configuration stored for the session SHALL be the profile's configuration, with the session's system prompt and reasoning effort. A selection that changes the binding to any other provider or model SHALL NOT include the profile's parameters. Re-selecting the current binding SHALL preserve the session's configuration overrides such as `max_tokens` (see "Re-selecting the current model is a no-op"). This SHALL hold whether the model is selected locally or by a mesh client.

#### Scenario: Selecting the profile's model keeps its parameters
- **WHEN** a profile sets `max_tokens = 16384` and `enable_thinking = false` for `llama_cpp` model `M`, and a client selects `llama_cpp/M` for a session bound to another model or to none
- **THEN** the session's stored configuration contains `max_tokens = 16384` and `enable_thinking = false`
- **AND** the provider for that session is built with those values

#### Scenario: Selecting another model does not inherit them
- **WHEN** the same profile is active and a client selects `llama_cpp/N`
- **THEN** the session's stored configuration contains none of the profile's parameters

#### Scenario: Switching back restores the profile's parameters
- **WHEN** a session selects `llama_cpp/N` and then selects `llama_cpp/M` again
- **THEN** the session's stored configuration contains the profile's parameters

### Requirement: Re-selecting the current model is a no-op
A model selection that names the provider, model and provider node the session is already bound to SHALL NOT change the session's stored configuration or emit model-change events. The local node SHALL be treated as one node whether it is given as no node, `local`, or this node's own id.

#### Scenario: Automatic re-selection after first use
- **WHEN** a session bound to the profile's model receives a selection for the same provider and model
- **THEN** its configuration binding is unchanged and no `ProviderChanged` event is emitted

#### Scenario: Re-selection keeps an explicit configuration
- **WHEN** a session's configuration was set with `set_llm_config` to `max_tokens = 4096` for the profile's model, and a client then selects that same model
- **THEN** the session keeps `max_tokens = 4096`

### Requirement: Explicit configuration takes precedence
A configuration set through `set_llm_config` SHALL be stored as given, without merging the profile's parameters into the stored configuration. When the provider is built, parameters the stored configuration omits SHALL resolve first from the provider's static configuration, then from built-in model defaults, and finally from the provider implementation's own defaults, not from the profile.

#### Scenario: Explicit configuration overrides the profile
- **WHEN** the profile sets `max_tokens = 16384` and `set_llm_config` stores `max_tokens = 4096` for the profile's model
- **THEN** the provider is built with `max_tokens = 4096`

#### Scenario: Profile overrides model defaults
- **WHEN** the profile sets `temperature = 0.6` for its model, the profile's model is selected, and the built-in defaults for that model suggest a different temperature
- **THEN** the provider is built with `temperature = 0.6`

### Requirement: Delegates are configured under the agent
An `[agent]` configuration SHALL accept `[[delegates]]`, an array of tables with the same keys as a delegate of a `[quorum]` configuration. The default SHALL be an empty array. Each entry SHALL become a roster member with origin `config`. An unknown key in an entry SHALL be a load error. Two entries with the same `id` SHALL be a load error naming the ID. An entry with `isolation = "isolated"` SHALL be a load error unless `[agent.workspace] enabled = true`.

#### Scenario: Agent configuration with delegates loads
- **WHEN** a configuration has `[agent]` and two `[[delegates]]` entries `coder` and `reviewer`
- **THEN** the configuration loads
- **AND** the runtime's roster lists `coder` and `reviewer` with origin `config`

#### Scenario: Unknown delegate key is rejected
- **WHEN** a `[[delegates]]` entry under an `[agent]` configuration contains a key that is not a delegate setting
- **THEN** loading fails with an error naming the key

#### Scenario: Duplicate delegate ID is rejected
- **WHEN** two `[[delegates]]` entries have `id = "coder"`
- **THEN** loading fails with an error naming `coder`

#### Scenario: Isolated delegate without the workspace service is rejected
- **WHEN** a `[[delegates]]` entry sets `isolation = "isolated"` and `[agent.workspace] enabled` is false or absent
- **THEN** loading fails with an error naming the delegate and `[agent.workspace]`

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

### Requirement: Snapshot policy is configured under the agent
`[agent]` SHALL accept `snapshot_policy` (`"none"`, `"metadata"` or `"diff"`). When absent, the policy SHALL be `diff`, as before. The root agent and every delegate SHALL use it. Any other value SHALL be a load error naming `snapshot_policy`.

#### Scenario: Snapshot policy can be turned off
- **WHEN** an `[agent]` configuration sets `snapshot_policy = "none"`
- **THEN** the runtime's root agent and its delegates use snapshot policy `none`

#### Scenario: Invalid snapshot policy is rejected
- **WHEN** `[agent]` sets `snapshot_policy = "sometimes"`
- **THEN** loading fails with an error naming `snapshot_policy`

### Requirement: Quorum configuration is deprecated
A configuration written with `[quorum]` and `[planner]` SHALL still load and SHALL produce the same runtime as before: the planner as the root agent and the delegates as roster members. Loading it SHALL emit one deprecation notice that names `[agent]`, `[[delegates]]` and `[agent.delegation]` as the replacement. A file that contains `[agent]` together with `[quorum]` or `[planner]` SHALL be a load error.

#### Scenario: Quorum configuration loads with a deprecation notice
- **WHEN** a configuration with `[quorum]`, `[planner]` and one `[[delegates]]` entry is loaded
- **THEN** the runtime's root agent uses the planner's model, tools and system prompt, and the roster lists the delegate
- **AND** exactly one deprecation notice naming `[agent]` is emitted

#### Scenario: Agent and quorum tables cannot be mixed
- **WHEN** a configuration contains both `[agent]` and `[quorum]`
- **THEN** loading fails with an error naming the unexpected table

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
