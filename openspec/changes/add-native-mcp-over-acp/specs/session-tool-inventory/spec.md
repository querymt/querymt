# Spec Delta

## ADDED Requirements

### Requirement: Native tools use the session inventory
A native server SHALL appear as client origin with MCP source by name. Ordinary declarations and independent providers SHALL get the same non-overriding client attachment exemption from the tool policy and allow list while attached, unless `strict_tools` is enabled. Denies, applicable session disables, and approval lists still apply. Independent servers follow ordinary servers in successful attach order within MCP precedence. Catalog admission, inventory and execution SHALL use these rules.

#### Scenario: Admission is not delegated to providers
- **WHEN** a built-in-only profile omits the provider from its allow list and a client attaches a non-conflicting native server
- **THEN** ordinary and independent attachments are offered and can run until removed; neither attachment can bypass strict mode, and denies and applicable disables still take precedence

#### Scenario: Native name collisions respect precedence
- **WHEN** a native and an existing eligible MCP server provide the same tool and a denied built-in claims a second shared name
- **THEN** the earlier eligible server wins the first name, the built-in still claims the second, and the inventory shows the losers as shadowed with no fallback at execution

### Requirement: Pin each offered tool to its authority
A native call SHALL use the advertised definition and supplying registration for the authorized actor and policy context. QueryMT SHALL recheck the live route, generation, policy and permission before dispatch. A lost, changed or disallowed binding SHALL fail the pending call rather than switching implementations, inheriting a different provider's permission or using a stale tool approval.

#### Scenario: Route changes after approval
- **WHEN** a tool disappears or is disabled between selection and dispatch and an identically named substitute is available
- **THEN** the outstanding call fails as unavailable, neither provider executes it and an earlier tool approval cannot authorize the substitute

### Requirement: Revoke native tools promptly and privately
Attach, detach, refresh, registration loss and disconnect SHALL update the affected inventory and notify attached clients through the existing tools-changed notification when it changes. Loss SHALL immediately prevent dispatch even during a turn. Native diagnostics, inventory and durable configuration SHALL NOT expose routing IDs, raw metadata, credentials, private error data or rejected input payloads.

#### Scenario: Provider drops during a turn
- **WHEN** one independent provider disconnects during a call
- **THEN** its call ends once, attached clients receive the change hint and the next inventory and model offer exclude its tools while other tools and the session continue

#### Scenario: Transport secrets stay private
- **WHEN** a native declaration, carrier metadata, error data and rejected `requestState` contain unique secret markers
- **THEN** none appears in inventory, model input, notices, logs, traces, journal, replay or snapshots and any configured-server record contains only the name and `acp` transport
