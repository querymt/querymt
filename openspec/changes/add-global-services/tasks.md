# Tasks

Use `querymt-agent` test fixtures under `global_services` with test-only registrations, temporary configuration directories and isolated storage. Exercise production loading, dispatch and shutdown paths. Use the focused command in section 5 with the named test for each task. No live external dependencies.

## 1. Registration and application configuration

- [x] 1.1 Add the catalog and separate definitions from running instances. Reject repeated names before starting work. `global-services / Duplicate registration` (`duplicate_registration`).
- [x] 1.2 Load the optional application file once via the shared directory resolver. Test directory precedence, missing and empty files, no writes, and logged read, syntax and container errors. `global-services / Missing configuration` (`missing_configuration`); `global-services / Unusable application file` (`unusable_application_file`).
- [x] 1.3 Match tables to registrations. Verify logging for unknown entries and isolation of bad entry types and non-boolean flags. `global-services / Unknown section` (`unknown_section`); `global-services / Invalid activation settings` (`invalid_activation_settings`).
- [x] 1.4 Implement the activation default, explicit true and false, and untouched service settings. Validation may run inside the fallible start factory. Prove neither validation nor startup runs when disabled. `global-services / Empty section enables a service` (`empty_section_enables_a_service`); `global-services / Service owns nested settings` (`service_owns_nested_settings`); `global-services / Disabled settings remain intact` (`disabled_settings_remain_intact`).
- [x] 1.5 Document the file location, restart rule, activation table and error behavior in `docs/docs/agent/configuration.md`. Verify the documented paths and defaults against the loader tests above; leave profile examples unchanged. Note the newly read path in `CHANGELOG.md` under Unreleased.

## 2. Process ownership

- [x] 2.1 Give each service access to shared resources at construction. Track status and isolate validation and startup errors. Assert diagnostics and successful sibling calls. `global-services / Service rejects its settings or fails to start` (`service_rejects_its_settings_or_fails_to_start`).
- [x] 2.2 Attach the registry in `qmtcode` through an opt-in `AgentProfiles` constructor. Thread handles through runtime construction. Exercise explicit profile input, reload, eviction, two clients and process restart. `global-services / Profiles share one instance` (`profiles_share_one_instance`); `global-services / Configuration takes effect on restart` (`configuration_takes_effect_on_restart`).
- [x] 2.3 Close admission and signal all started services on normal and early exits. Check repeated cleanup, a failed stop and no stop on disabled entries. `global-services / Process teardown` (`process_teardown`).
- [x] 2.4 Document the new Rust entry point and ownership in its API docs. Verify existing constructors remain usable without a registry by running the existing profile tests.

## 3. Internal calls

- [x] 3.1 Dispatch by name without a client. Exercise a nested call through the registry without holding its lock across the handler. `global-services / Internal calls share the registry` (`internal_calls_share_the_registry`).
- [x] 3.2 Return unavailability without an implicit start or wait. Verify with a disabled target and one that has not started yet. `global-services / A dependency is not ready` (`a_dependency_is_not_ready`).
- [x] 3.3 Document internal lookup and the absence of startup ordering on the registry API. Check the documented failure result against `a_dependency_is_not_ready`.

## 4. ACP adapter

- [x] 4.1 Register the two agent-level methods only for hosted compositions. Exercise capability discovery and absent-method errors over stdio and WebSocket. `global-services / Empty and absent registries differ` (`empty_and_absent_registries_differ`).
- [x] 4.2 List definitions and statuses without invoking factories or exposing settings. `global-services / List before opening a session` (`list_before_opening_a_session`).
- [x] 4.3 Route only public operations. Test the JSON envelope, round-trip values and attempts to reach internal operations on both transports. `global-services / Call without session context` (`call_without_session_context`); `global-services / Private operation stays private` (`private_operation_stays_private`).
- [x] 4.4 Map dispatch errors to ACP codes and reasons. Assert call counts and successful follow-up. `global-services / Invalid and unavailable calls` (`invalid_and_unavailable_calls`); `global-services / Operation failure is local to the call` (`operation_failure_is_local_to_the_call`).
- [x] 4.5 Document both wire methods in `docs/docs/agent/api_reference.md`, check example payloads against transport fixtures, and add the capability change to Unreleased. Record the optional `querymt-gpui` follow-up without changing the client.

## 5. Integration checks

- [x] 5.1 Set `F=dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote` in the devShell. Run `cargo check -p querymt-agent --features "$F" --example qmtcode` and `cargo check -p querymt-agent --features "$F" --lib --tests`. Both must pass.
- [x] 5.2 Run `cargo nextest run -p querymt-agent --lib --tests --features "$F" -E 'test(/global_services/)'`. Confirm the named scenarios run and pass, then run `cargo t-agent` for regressions.
  - Focused run: 20 passed. Unfiltered `cargo t-agent` with `--no-fail-fast --test-threads 8`, in a loopback-only network namespace: 863 passed, 6 skipped. An earlier partial run under concurrent builds hit a 5 s timeout in `loaded_session_emits_live_delegation_completion_without_reloading`; it passed in every later run.
- [x] 5.3 Run `cargo fmt -p querymt-agent -- --check` then `cargo clippy -p querymt-agent --all-targets --features "$F" -- -D warnings`. Require clean output.
- [x] 5.4 Check direct consumers with `cargo tree -i querymt-agent --workspace --depth 1`. Confirm no existing constructor or feature requirement changed and check affected consumers with their CI features. Run `openspec validate add-global-services --strict` and resolve any errors.
