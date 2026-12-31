# Design: ownership of global services

## Context

In `crates/agent/examples/qmtcode.rs`, `run` creates shared infrastructure, a profile catalog and an active runtime before serving clients. `ProfileRuntimeManager::runtime_for_profile` in `crates/agent/src/profiles.rs` can build more runtimes. Putting a service in each runtime would give it multiple owners and tie its lifetime to profile reloads.

This builds on Viktor's [kernel and extensions refactor](https://github.com/querymt/querymt/pull/1400). Use its composition root to share one registry and its extension router to expose two methods. A runtime owns the adapter, never the services behind it. The distinction preserves the existing `agent-extensions` startup and dependency rules for runtime features without imposing them on application services.

## Goals / Non-Goals

Adding a service should require registering its implementation, not editing an application-wide settings schema or the ACP router. A service can use shared infrastructure, do work without a client, expose operations, or combine those roles. This is an in-process contract, not a plugin interface or a second agent runtime.

## Decisions

### Keep registration separate from activation

Add a `global_services` module in `querymt-agent`. Keep a catalog of definitions (unique name, public operations, factory) even when no instance runs. Reject duplicate names before starting any service. Build the catalog in application code, not from TOML: an empty build is valid and an unrecognized section cannot load code. Status comes from the registry; listing never constructs a service.

The application owns the registry. A service gets its settings and access to shared application resources through its factory, not through an active session. Use the original shared infrastructure from `AgentInfra::shared_with_db_path` (`crates/agent/src/api/agent.rs`), before `build_profile_runtime` specializes its copy. A service chooses which resources it needs. It owns its state, work, validation and cleanup, including cleanup of partial work on a failed start.

### Read one small configuration envelope

Resolve `config.toml` via `crates/querymt-utils/src/providers.rs` `config_dir`. Keep this path separate from `qmtcode_profile_catalog` and its explicit profile argument. Read once during serving startup, not during profile listing or other one-shot commands. No new profile watcher.

Parse the file into TOML values before looking at individual entries. An unreadable or malformed file or invalid `services` container yields an empty configuration and a log diagnostic. A missing file is normal. Other top-level sections are not service definitions. Check each known entry independently; only remove its immediate `enable` flag. Do not deserialize the whole file into a map of typed service settings: one bad value would otherwise reject its siblings. A false flag skips construction entirely. Keep diagnostics tied to the path, service and failing field where known, without dumping settings.

| Registered service | Action | Status |
| --- | --- | --- |
| No entry or `enable = false` | Do not validate or start | `disabled` |
| Table, flag omitted or true | Pass the remaining table to the service and start it | `ready` on success |
| Invalid entry, rejected settings or failed start | Log and isolate | `error` |

### Share a handle, not ownership

Add an opt-in composition path on `AgentProfiles` (`crates/agent/src/api/profiles.rs`, alongside `new`) taking a registry handle. Keep existing constructors unhosted. Pass the handle through `ProfileRuntimeManager` and `build_profile_runtime` into `AgentBuilder::build` in `crates/agent/src/api/agent.rs`. Do not add a required field to the public `AgentInfra` struct. Register a small adapter in the root extension list only when a handle is present.

In `run`, create the registry before the first runtime, start services before accepting clients and keep the owner outside the serving block. Route successful, failed and aborted exits through the same cleanup. Close admission first, signal every started service once, and join cleanup within the existing shutdown budget before releasing shared infrastructure. Do not let one slow or failed stop prevent other stop requests. Dropping a runtime releases only its handle.

### Distinguish internal dispatch from ACP exposure

Follow `Profiles::install` in `crates/agent/src/profile_methods.rs` for method registration, without session scoping. The router supplies capability discovery on both transports. A single list and call pair works even for an empty registry; per-operation router methods would couple application registration to every runtime's method table.

List public operation names from definitions, including for disabled entries. For a call, validate the envelope, resolve the registration and check readiness before looking up the operation. Only the internal path can reach internal operations. The ACP adapter selects the public path itself; nothing in the request can select the internal path. Services define their own inputs and outputs. A session reference inside input is data, never a request to choose a different registry.

Runtime callers and services use the registry directly. Acquire a callable handle and release the registry lock before invoking service code so a handler can call a peer service. Use a non-owning lookup handle inside stored services to avoid reference cycles. A target that has not started is unavailable; the registry neither waits for it nor starts it. No dependency ordering is promised.

## Risks / Trade-offs

- A pre-existing `config.toml` may now be read. Document the path and log invalid configuration without preventing ordinary profile use.
- A service can be ready but unable to complete a particular request. Keep call failure separate from activation status; callers handle failures explicitly.
- Discovery does not describe service-specific settings or provide a way to edit them. A future configuration UI needs a separate contract.

## Migration Plan

No settings move. Existing constructors and unhosted capability sets stay unchanged. `querymt-agent` uses its existing TOML and ACP support; no new dependencies or feature flags. The same adapter serves stdio and WebSocket regardless of `remote`, `api` or `dashboard-server`. No database migration or changes to Python, mobile FFI or wasm32-wasip1 plugins. Rollback removes the opt-in composition and leaves the hand-edited file intact.

## Settled Decisions

1. **Events:** A subscribing service owns one subscription to the shared process event feed, not one per profile. It keeps the subscription across profile runtime replacement and releases it on stop. Session titles is the first consumer of this pattern; the registry adds no subscriber, new event system, or blanket exactly-once delivery guarantee.
2. **Startup:** Start services independently, with no startup order or dependency graph. Callers must handle unavailable services. Revisit this only when a concrete dependency exists.
3. **Crate:** Keep the registry in `querymt-agent` at the application composition boundary. Extract a crate only when real reuse justifies it.
