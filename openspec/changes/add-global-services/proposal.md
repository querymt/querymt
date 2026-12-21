# Global services in qmtcode

## Why

A profile describes an agent, not the application running it. Work shared across profiles needs one owner even when no session is open. Changing profiles should neither change the available services nor start another copy.

## What Changes

- Give each `qmtcode` process one registry. It knows which services are available, starts and stops them, reports their status and routes calls.
- **BREAKING (configuration):** `qmtcode` now reads `config.toml` in its configuration directory at startup. A previously unrelated file at that path may take effect. Missing files require no setup. Only `[services]` is defined here.
- Reserve only `enable` under `[services.<name>]`. The service owns everything else in its table, including validation, defaults and how it uses shared resources.
- **BREAKING (ACP discovery):** add `querymt/services/list` and `querymt/services/call` to hosted agents. Discovery includes disabled services. Only operations a service exposes to clients are callable over ACP. Internal work does not require ACP.

## Non-goals

No concrete services, migration of profile settings, new event system, dependency management, remote service calls, live configuration changes or UI. No generic policy for how services do or account for work.

## Capabilities

### New Capabilities

- `global-services`: process-wide service registration, configuration, lifecycle, discovery and invocation.

### Modified Capabilities

None. The new methods follow `agent-extensions`; neither profile configuration nor the lifecycle of runtime extensions changes.

## Impact

`querymt-agent` gains the registry, an opt-in Rust composition entry point for `qmtcode`, and two JSON methods on existing ACP transports. No new feature flag; stdio and WebSocket use the same registration. Existing Rust callers need not opt in. Document the new TOML and ACP contracts and note both under Unreleased. `querymt-gpui` can consume discovery later; no client change here.

No change to profile TOML/JSON, existing method payloads, hooks, middleware, provider or plugin contracts, session storage, Python bindings or typeshare types.
