# Global services

## Purpose

Let an application host services once for all profiles and sessions, while each service decides what it does and which operations, if any, clients may call.

## ADDED Requirements

### Requirement: Registration belongs to the process
`qmtcode` SHALL keep one registry of available services per process. Each registration MUST have a unique, nonempty, case-sensitive name. Registration SHALL NOT require a configuration section, a client, a profile selection or an open session. Configuration alone SHALL NOT register a service.

#### Scenario: Duplicate registration
- **WHEN** two registrations claim the same name
- **THEN** the application rejects the duplicate before starting services and identifies the conflicting name

#### Scenario: Unknown section
- **WHEN** a section names an unregistered service
- **THEN** the application logs the unknown name, creates no entry for it and processes other sections normally

### Requirement: One optional application file
At startup `qmtcode` SHALL read `config.toml` once from the first nonblank directory setting among `QMT_CONFIG_DIR` and `QMT_HOME`, defaulting to `~/.qmt`. Only the `services` table is defined here; it defaults to empty. Profiles, including an explicit profile file, SHALL NOT supply or override service settings. The application SHALL NOT write or watch this file.

#### Scenario: Missing configuration
- **WHEN** the file is absent, empty or has no `services` table
- **THEN** all registered services are disabled and no file is created

#### Scenario: Configuration takes effect on restart
- **WHEN** the user edits the file and switches or reloads profiles
- **THEN** the current services keep their settings and the next process uses the edited file

#### Scenario: Unusable application file
- **WHEN** the file cannot be read, contains invalid TOML or has a non-table `services` value
- **THEN** `qmtcode` logs the path and reason, starts with all services disabled and continues serving profiles

### Requirement: Only the activation flag belongs to the registry
`services.<name>` SHALL be a table. Absence disables the service. In a present table, `services.<name>.enable` SHALL be a boolean defaulting to `true`. If false, the registry SHALL skip service validation and startup. Otherwise it SHALL pass every other entry unchanged to the service, which alone defines its settings, defaults and validation. The registry imposes no additional size limits or units.

#### Scenario: Empty section enables a service
- **WHEN** a registered service that accepts defaults has an empty section
- **THEN** it receives an empty table and starts once

#### Scenario: Service owns nested settings
- **WHEN** an enabled section contains `enable = true`, custom values and a nested table with its own `enable` key
- **THEN** only the top-level flag is removed and the service receives the original TOML values and structure

#### Scenario: Disabled settings remain intact
- **WHEN** a section contains `enable = false` and settings the service would reject
- **THEN** no service validator or startup runs, status is `disabled` and the file is unchanged

### Requirement: Failures are isolated by name
A non-table entry, non-boolean flag, service validation failure or startup failure SHALL put only that service in `error`. The application SHALL log the name and reason, continue starting other services and reject calls to the failed service.

#### Scenario: Invalid activation settings
- **WHEN** one service entry is a scalar and another has `enable = "false"`
- **THEN** each is logged and marked `error` without running either service, and a valid sibling starts

#### Scenario: Service rejects its settings or fails to start
- **WHEN** one service rejects its own settings or fails during startup
- **THEN** its failure is logged and visible as `error` while another ready service still handles calls

### Requirement: Services outlive individual runtimes
The application SHALL start each enabled, valid service once, independently of client connections and profile lifetimes. On process shutdown or aborted application startup it SHALL stop accepting new service calls and ask each successfully started service to stop once. A stop failure SHALL be logged without preventing other stop requests.

#### Scenario: Profiles share one instance
- **WHEN** two connections use different profiles and one profile runtime is replaced
- **THEN** both still observe the same service instance and it has neither stopped nor restarted

#### Scenario: Process teardown
- **WHEN** startup aborts after services start or the application shuts down normally
- **THEN** new calls are refused and all started services receive exactly one stop request even if one fails to stop

### Requirement: Discovery is independent of activation
Hosted agents SHALL advertise `querymt/services/list` and `querymt/services/call` in `querymt/capabilities.methods` on ACP stdio and WebSocket. The wire names have a leading `_`. Neither method requires a session or profile. Agents without the registry SHALL advertise neither method and return method-not-found (`-32601`) for both.

#### Scenario: Empty and absent registries differ
- **WHEN** a client checks capabilities and calls `_querymt/services/list` with `{}`
- **THEN** a host with zero registrations advertises both methods and returns `{"services":[]}` while an agent without the registry advertises neither and rejects both methods as not found

### Requirement: List every available service
`querymt/services/list` with `{}` SHALL return `services`, an array with one entry per registration: `name` (string), `status` (`disabled`, `ready` or `error`) and `operations` (array of public operation names). `ready` means started, not that every call will succeed. The list SHALL NOT expose settings or internal operations, validate settings or start services.

#### Scenario: List before opening a session
- **WHEN** a client lists services before selecting a profile or opening a session
- **THEN** it sees ready, failed, explicitly disabled and never-configured registrations, including services with no public operations, without changing their state

### Requirement: A service controls its public operations
`querymt/services/call` SHALL accept `service` and `operation` (nonempty strings) and `input` (a service-defined JSON value). For a ready service it SHALL dispatch only an explicitly public operation, passing `input` unchanged and returning `{"output":<service result>}`. The registry SHALL NOT interpret the input as routing or configuration.

#### Scenario: Call without session context
- **WHEN** a client calls a public operation with structured input and no session or profile
- **THEN** the service receives that input once and the client receives its result under `output`

#### Scenario: Private operation stays private
- **WHEN** a client guesses the name of an internal operation on a ready service
- **THEN** the call fails exactly as for an unknown operation and no handler runs

### Requirement: Internal work does not require public exposure
A service SHALL be able to work without offering any ACP operations. The runtime and other services SHALL be able to call operations made available to them through the same registry without an ACP connection. Calls SHALL NOT implicitly enable or start another service, arrange startup order or require dependency declarations.

#### Scenario: Internal calls share the registry
- **WHEN** a runtime and another service call an internal-only service without a connected client
- **THEN** both reach the same ready instance and no operation becomes public

#### Scenario: A dependency is not ready
- **WHEN** one service calls a registered service that is not ready
- **THEN** the caller receives an unavailable result without starting the target or changing either service's status

### Requirement: Call failures do not change activation
ACP SHALL return invalid params (`-32602`) for malformed calls, unknown services, unknown public operations on ready services or rejected input. A known service that is not ready SHALL yield `data.reason = "unavailable"`; execution failure SHALL yield `data.reason = "failed"`. Both are server errors (`-32603`). A service rejection or execution failure SHALL include an actionable, client-facing reason in the standard JSON-RPC `message`, not raw internal diagnostics. No call failure SHALL disable the service or affect other registrations.

#### Scenario: Invalid and unavailable calls
- **WHEN** a client supplies a malformed call, an unknown name, invalid input or a disabled or failed target
- **THEN** invalid requests return `-32602` and well-formed calls to unavailable targets return `-32603` with reason `unavailable`, without executing the operation

#### Scenario: Operation failure is local to the call
- **WHEN** a ready service fails an operation
- **THEN** the client receives `-32603` with reason `failed` and a subsequent call can succeed without restarting the service
