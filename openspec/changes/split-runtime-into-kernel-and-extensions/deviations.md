# Deviations

## DEV-1: Before-measurements rerun with a narrower matrix
- Ref: tasks.md 1.1
- Planned: reuse the table of `split-agent-runtime-crate` task 1.1 if `rustc -V` is 1.100.0, otherwise rerun `scripts/measure-agent-edit-loop.sh` with the same probes.
- Implemented: `rustc -V` is 1.100.1, so the edit-loop table was rerun with the same four probe files and the same three commands, two runs each. The two fresh-worktree rows and the concurrent-build row of the old table were not rerun; the old values (232 s / 8.1 GB, 190 s / 5.2 GB, 254.6 s / 8.3 GB) stay the reference for those cases and are not valid for 1.100.1.
- Why: budget of the session; the cold-build cases take about 4 minutes each and cannot be measured while other builds run.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The edit-loop rows, which are what task 3.12 compares against, were rerun on the new compiler with the same probes; the cold rows keep their 1.100.0 values and are marked as such under task 1.1. No requirement depends on them.

## DEV-2: The count baseline is one combined file made from the tree after group 2 was written
- Ref: tasks.md 1.2 and "The count check"
- Planned: `baseline/nextest-names.txt` from `cargo nextest list` for the two packages at the start of the change.
- Implemented: one combined, sorted file (binary id removed, module path kept; runtime 3541 names, agent 632 names, total 4173, no duplicate between the two packages). It was listed after the group 2 code was written, so the 28 names under `extension::` and `agent::local_session::` of `querymt-agent-runtime` were removed by prefix; no other test was added to either package. The new tests of `querymt-agent-core` (`type_map_holds_values_that_are_not_clone`) and `querymt-agent-services` (`tool_without_after_call_sets_nothing_off`, `tool_without_a_restricted_definition_is_not_offered`) are outside the two packages of the baseline.
- Why: the listing needs a full build of the agent package; it was done once, in the last step of the session.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The runtime part of the file equals today's listing minus exactly the 28 tests of `extension::` and `agent::local_session::` (checked by the reviewer with `cargo nextest list` and `LC_ALL=C comm`). The file keeps the full module path, from which the normalization of "The count check" is derived on both sides; tasks.md 1.2 says so.

## DEV-3: `baseline/typeshare/` holds one file
- Ref: tasks.md 1.3
- Planned: a tree copied from the output of `scripts/generate-types.sh`.
- Implemented: the script writes exactly one file, `target/generated/types.ts`, and the script has no output-directory argument, so `baseline/typeshare/types.ts` is that file (3671 lines, typeshare 1.13.4 from `~/.cargo/bin`). Two runs gave identical files. It differs from the 3466-line `split-agent-runtime-crate` baseline by the recipe fields that landed since.
- Why: the script's interface.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The script writes one file; `diff -r` over the one-file tree is the verification the task asks for.

## DEV-4: The kernel allowance is raised by the extension API
- Ref: tasks.md 1.6, 2.6, 2.7; design D15 ("only ever lowered")
- Planned: the allowance starts at today's measured values and is only lowered.
- Implemented: at `063141420` the measured values were 40901 production lines and `worktree` 154 (other words in `scripts/agent-kernel-allowance.json`). Group 2 adds the module `extension/` and `agent/local_session.rs`, which D1 puts on the kernel file list, so the allowance is 43331 lines and `worktree` 156 (the two `use` paths `querymt_agent_core::worktree::domain::ExecutionMode` and `querymt_agent_services::worktree::gate::…` of `extension/session_placement.rs`). The public-item list grew from 1168 to 1327 items, all in `extension/*.rs` and `agent/local_session.rs`.
- Why: the API of D2 to D7 is kernel code by design.
- Contradicts a requirement or design decision: no (the design says tasks that add kernel code on purpose may do so; D15's "only lowered" is read as from here on)
- Status: accepted
- Ruling: Phase 2 adds kernel code by design (D1 puts `extension/` on the kernel list), so the starting value must include it. design.md D15 now says the starting values are those measured once the phase-2 API is in; from then on they are only lowered. The review fixes raised the budget once more, to 43382 lines, and the public-item list now also records the members of public traits (1214 items at `063141420`, 1402 now, the 188 added all in `extension/` and `agent/local_session.rs`).

## DEV-5: Signatures of the extension API differ from the sketches
- Ref: design D2, D3, D4, D6, D7; tasks.md 2.1 to 2.5
- Planned: the signatures of the design sketches.
- Implemented: the differences are listed in design.md D2 ("The signatures above were compiled in phase 2"), which is updated in the same change: `Stage: Send + Sync + 'static`, `StageOutcome: 'static`, the erased raiser answers an `Option`, `b.method` takes the extension `Arc`, `Method::Params: 'static`, `MethodHandler` bound, a duplicate is reported by `extension()` or `build()`, `build()` returns `InstalledExtensions`, extra `InstallError` variants, `SessionPlacement`/`ModelSelection`/`ModelSource`/`SessionTools`/`MemberInstaller` argument types, and the error type of `LocalSession` calls.
- Why: the sketches had not been compiled.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The differences are listed in design.md D2 and fit D2 to D7: each is a compiled form of the sketch, none changes a requirement. The review added two lifecycle and builder rules to the same list (a dropped `start`/`shutdown` future leaves no extension unasked; a builder whose `extension()` failed refuses to build).

## DEV-6: `LocalSession` is new, not an existing type
- Ref: design D3, D7, D8 G8; tasks.md 2.5
- Planned: tasks.md 2.5 says "Add `LocalSession` over `ActorRef<SessionActor>`"; D3 says the kernel already has `LocalSession::runtime()`.
- Implemented: no `LocalSession` existed. `agent/local_session.rs` adds `LocalSession` (session id, actor, per-session `TypeMap`), `CallTimeouts`, `LocalCallError` and a generic `ask_with_timeouts` that the type uses and that the test actor exercises. `runtime()` is not added. The registry does not hold a `LocalSession` yet; nothing calls it outside tests.
- Why: group 2 has no caller; `SessionActorRef` stays until task 5.4.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D3 and D7 name `LocalSession` as if it existed; adding it is what task 2.5 asks for, and design.md D2 records that `runtime()` is not part of it yet. Whoever wires it into the registry (tasks 4.1, 5.4) must keep one `LocalSession` per live session and hand out clones, or the per-session state splits; the type's doc says so.

## DEV-7: `AfterCallCx` and `RestrictedCx` omit what depends on `TurnPrincipal`
- Ref: design D6 (the `AfterCallCx` table); tasks.md 2.2 (b)
- Planned: `AfterCallCx` gives the turn's `TurnPolicy`, `allows_tool(name)`, the stored origin and `require_authority()`.
- Implemented: those four are not in the trait, because `TurnPolicy` and `OriginId` do not exist until tasks 3.9 and 5.1. Adding methods to a `dyn` trait that no implementor has yet is not a break; task 5.1 adds them. `RestrictedCx` has only `session_id` and `cwd`, for the same reason.
- Why: the types come later.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The members depend on types of tasks 3.9 and 5.1; adding methods to a `dyn` trait with no implementor breaks nothing. tasks.md 5.1 now names the four members to add.

## DEV-8: Name clash of `SessionHost`
- Ref: design D3; tasks.md 2.1
- Planned: the list port `SessionHost` in `extension/`.
- Implemented: as planned, but `agent/handle/session_control.rs` has an enum of the same name (`pub(crate) use … SessionHost` in `agent/handle/mod.rs`) that task 7.9 removes. The two are never imported into one scope; `extension::SessionHost` is the trait. Noted so that a reader of the public-item list is not surprised by two `SessionHost` entries.
- Why: the enum is replaced by the port in task 7.9.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The enum is `pub(crate)` and removed in task 7.9; the trait is the only public `SessionHost`.

## DEV-9: Warnings and the stage tests use `tracing`
- Ref: spec agent-extensions ("logged at warning level"); tasks.md 2.2, 2.3
- Planned: not stated.
- Implemented: the lifecycle and the enrich phase log with `tracing::warn!`, so the tests can assert the warning with `test_utils::warn_capture::WarnEvents`. The rest of the crate mixes `log::` and `tracing::`.
- Why: the capture helper reads `tracing` events only.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The spec asks for warning level and names no logging crate; `tracing` is already used in the crate.

## DEV-10: The capabilities generator lives in the runtime package
- Ref: tasks.md 1.4, 3.5
- Planned: task 1.4 does not name the package; its notes suggested a generator over the public API (`Agent::builder()`).
- Implemented: the twelve capability files come from `#[ignore]`d tests in `crates/agent-runtime/src/control/capabilities_baseline_tests.rs`, built on `AgentConfigBuilder`, a stub `ProfileRuntimeHost` and the LAN mesh bootstrap of the runtime's own tests. The two config files come from `crates/agent/tests/it/config_baseline.rs` (public API). The effective configuration is recorded as the `{:#?}` text of `SingleAgentConfig`, which has no `Serialize`.
- Why: the golden test of 3.5 runs with `cargo t-runtime` and has to build the same twelve states; the profile host and mesh fixtures exist there.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Task 1.4 names no package, and tasks.md 1.4 records the generator names, commands and this choice. Checked in review: the twelve files are what the pre-3.1 code gives (the generator run on a scratch worktree of `37cca05` gives byte-identical a, b and c files), rerunning every generator on the current tree gives a byte-identical `baseline/`, and the report reads only the facts the fixture sets (workspace service, profile host present, mesh present).

## DEV-11: Method handlers keep their own parameter parsing
- Ref: design D4 ("The router parses once and answers invalid-params itself"); tasks.md 3.1
- Planned: each method is a `Method` type with its own `Params` and the router answers invalid-params.
- Implemented: every method registered in 3.1 has `Params = RawParams` (the text of the parameters plus the session id the transport reads) and `Reply = RawReply`; its handler calls the existing `handle_ext_*` function, which parses its own parameters. Typed `Params` per method come with the tasks that move each feature behind its extension (3.2, 3.11).
- Why: the handlers answer invalid parameters in at least five different shapes (`{"error": …}`, `{"message": …}`, a bare string, the mesh access `invalid()` and a lenient `unwrap_or_default` in `ext_auth.rs`); a typed `Params` would have changed the wire answer of every method that is not the `{"error": …}` kind, and the specification says payload shapes are kept.
- Contradicts a requirement or design decision: yes (review). D4 decides "The router parses once and answers invalid-params itself"; with `RawParams` the router never answers invalid-params for any method, and the handlers keep the per-file helpers D4 removes. Deferring to 3.2/3.11 does not settle it: no later task plans typed `Params`, and at that point D4 (one router answer) and the spec ("payload shapes ... SHALL be kept") conflict for every method whose invalid-params answer is not the router's `{"error": …}` shape.
- Status: resolved
- Ruling: Resolved by the user's decision (b) "Per-method answer" (2026-12-10). A `Method` states its own invalid-params answer: `Method::invalid_params(serde_json::Error) -> Error`, whose default gives the router's shape (invalid-params with `{"error": …}`); the router parses once and answers with it before any handler runs, so today's wire answers are kept. The hook is in the extension API now (`extension/router.rs`, test `extension::router::tests::method_states_its_own_invalid_params_answer`), so that 3.2 adopts a stable contract instead of changing the API of group 2 again; `scripts/agent-kernel-public-api.txt` gains `Method::invalid_params` (DEV-13). design.md D2 and D4 ("The parameter type") say so. In place the 3.1 methods keep `RawParams`; tasks 3.2, 3.11 and the head of group 8 now carry the work of turning each moved method's `RawParams` into typed `Params` with its invalid-params answer kept, and the lenient `ext_auth.rs` reads as serde defaults.

## DEV-12: Router and runtime additions found by the first adoption
- Ref: design D2, D4; tasks.md 3.1
- Planned: a session-scoped method is served by the runtime that owns the session; extensions are installed by the composition root.
- Implemented: `MethodRegistration::on_connection_runtime()`: the scope is reported to the transport and the call is not handed over; all eight session-scoped methods use it, because each handler reads state of the connection's runtime (task 3.1 lists what). Items (2) to (4) of the original entry are split into DEV-13 by the review.
- Why: design D4 assumed that a handler reads only state of the owning runtime; none of the eight does.
- Contradicts a requirement or design decision: yes (review). Spec: no; the handlers are unchanged and still resolve the owner themselves, so "Session of another profile on one connection" and "Session of a delegate agent" keep today's result (the five handle tests listed under 3.1 pass). Design: D4 decides that the router hands every `session_scoped` call to the owning runtime and the handler runs there with `CallCx` carrying that runtime, and the Open Question says a method that needs connection state gets it "through `CallCx`". The opt-out on all eight methods leaves the hand-over without a production user, and D3's `SessionHost` then only serves code that 7.9 rewrites. The coder had also edited D4 while the entry was open; the review removed that paragraph (the finding stays under tasks.md 3.1).
- Status: resolved
- Ruling: Resolved by the user's decision (a) "Connection runtime" (2026-12-10), with the 3.1 finding as the reason. A session-scoped method is served by the connection's runtime and its handler finds the owner through the `SessionHost` list port. The code follows it: `MethodRegistration::on_connection_runtime()` and the router's hand-over (`serve_on_owner` and the `SessionHost` loop in `dispatch`) are removed; `session_scoped`, `attach_first` and `ext_method_scope` stay as what the transport reads. design.md D3 (the `SessionHost` bullet), D4 ("Every call is served by the connection's runtime"), the Risks entry and the Open Question say so; the spec is unchanged (the owner's answer is still given, by the handler). The router test `session_scoped_call_is_served_by_the_owning_runtime` is replaced by `session_scoped_call_is_served_by_the_connection_runtime`, and `session_nobody_claims_is_served_by_the_connection_runtime` asserts the decided behaviour (tasks.md 2.4). The spec scenarios "Session of another profile on one connection" and "Session of a delegate agent" pass through the five handle tests listed under tasks.md 3.1. The allowance is lowered to 43388 lines (DEV-13).

## DEV-13: Transport scope query, in-place composition on first use, raised allowance
- Ref: design D2, D3, D4, D15; tasks.md 3.1 (split from DEV-12 by the review)
- Planned: the transport reads the scope from the router (D4); extensions are installed by the composition root (D2); the allowance is only lowered except where a task adds kernel code on purpose (D15).
- Implemented: (1) `SendAgent::ext_method_scope(method, params)` with a default of `None`, answered by `LocalAgentHandle` from its router; `acp/shared.rs` asks it instead of a list of names; the two transport tests with a `SendAgent` double give the double the old table (`double_scope`). (2) A runtime with no installed extensions installs the in-place composition (`LocalAgentHandle::default_extensions`) on first use, so the ~100 callers of `LocalAgentHandle::from_config` need no change; `install_extensions` before first use replaces it, after first use fails with `AlreadyInstalled`. The in-place extensions have no `start`/`stop`, so a `start_extensions` before first use loses nothing. (3) The allowance is raised to 43420 lines and the public list to 1404 items (`on_connection_runtime`, `ext_method_scope`).
- Why: (1) `agent.as_any().downcast_ref` would have made the scope disappear for doubles, and D3's `local()` does not exist yet. (2) the lifecycle of the composition is task 7.9. (3) the router adoption is kernel code added on purpose by task 3.1.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D3 keeps `SendAgent` for the transport doubles and D4 leaves open how the transport reads the scope; design.md D4 ("Session scoping") now names `ext_method_scope` and that an empty session id is no scope (fixed in review: the in-place `RawParams` gave `Some("")` where the old table gave `None`, so a steer without a session id attached the session `""` before the handler's error). The first-use composition is the in-place step of D14 and 7.9 replaces it. The allowance raise is recorded here as D15 asks. Since DEV-12 was resolved by removing `on_connection_runtime` and the hand-over, and DEV-11 by adding `Method::invalid_params` (2026-12-10), the public list loses `MethodRegistration::on_connection_runtime` and gains `Method::invalid_params` (still 1404 items), and the allowance is lowered from 43420 to 43388 production lines.

## DEV-14: Extension state is reached through accessors on the handle, and the public fields are replaced
- Ref: design D3, D5; tasks.md 3.2
- Planned: the handle fields `scheduler_handle`, `oauth_service`, `model_inventory` and `recipe_downloads` become state of the extensions, and the code that uses them asks the extension.
- Implemented: the extension values `Schedules`, `Auth`, `Models`, `Recipes` own the state. The handle keeps one non-public field, `feature_state`, with the four `Arc`s (it builds the values, and the in-place composition installs the same ones), and offers `model_inventory()`, `oauth_service()` and `schedules()` for the code that has not moved behind a port. The public fields `model_inventory`, `oauth_service`, `scheduler_handle` are gone (the public-item list changes by the three accessors; `start_scheduler`, `scheduler` and `clear_scheduler_handle` are removed from the handle and are now on `Schedules`).
- Why: mesh, node manager and `remote_setup` read `model_inventory`, `oauth_service` and the scheduler slot until tasks 3.10 and 5.3 cut them; the design bans a lookup of another extension, so the handle holds the typed values for that time. The scheduler API cannot stay on `LocalAgentHandle` because task 3.11 moves it to another package.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D3 asks for exactly this move ("every other `impl LocalAgentHandle` file … becomes methods on that extension taking the handle"), and holding the typed values on the handle is not a lookup of another extension (D2). Fixed in review: `Schedules::slot()` and `Schedules::clear_scheduler_handle()` were added as `#[doc(hidden)] pub`, which D15 rules out ("there is no `#[doc(hidden)] pub` allowance"); they are plain documented `pub` now, as the field and the handle method they replace were public (the handle tests in `crates/agent` call both). Recorded in tasks.md: 3.10 removes `slot()` with its last caller. The public-item list is unchanged by the fix (`agent/handle/scheduler.rs` is not a kernel-list file).

## DEV-15: Lenient reads keep malformed parameters as the default
- Ref: tasks.md 3.2 ("the lenient reads of `ext_auth.rs` (`unwrap_or_default`) become serde defaults")
- Planned: `unwrap_or_default` on `querymt/auth/status` becomes `#[serde(default)]` on its `Params`.
- Implemented: `StatusReq` has `#[serde(default)]` fields and the `Params` is `Lenient<StatusReq>`, whose `Deserialize` reads the value and falls back to `StatusReq::default()` when it does not fit.
- Why: a plain `#[serde(default)]` struct rejects `null`, a number or a wrong field type, which `unwrap_or_default` accepted; the wire answer would change from a result to invalid-params. The task says the wire answer is kept.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D4 asks for "the same result from serde defaults" and DEV-11 (b) for the same wire answer; `Lenient<T>` is a serde `Deserialize` that gives the result of `from_str(..).unwrap_or_default()` for every valid JSON value (a `RawValue` is always valid JSON), asserted for `5`, `[1]`, `{"provider": 5}`, `null` and `{}`. design.md D4 ("The parameter type") and tasks.md 3.2 now name the wrapper.

## DEV-16: The two recovery methods parse their parameters in the handler
- Ref: design D4 ("The router parses once and answers invalid-params itself"); tasks.md 3.3
- Planned: each registered method has typed `Params` that the router parses.
- Implemented: `querymt/elicitation/listPendingSessions` and `querymt/elicitation/attachSession` have `Params = serde_json::Value` and their handlers parse the request after reading the connection state.
- Why: the dispatcher answers a connection without recovery support with the recovery-denied error before it reads the parameters; a typed `Params` would answer invalid-params first for a bad call from such a connection, which changes today's answer. `Method::invalid_params` cannot see the connection state.
- Contradicts a requirement or design decision: no (the spec keeps the answers; D4's parsing rule is the default)
- Status: accepted
- Ruling: D4 requires that these methods, called without connection state, answer the transport's denial; with typed `Params` a malformed call from such a caller would get invalid-params instead. The handler's error text is the dispatcher's old one (`from_value`, `{"error": …}`). design.md D4 ("Methods only a transport can serve") now states the exception. Fixed in review: the non-local `SendAgent` branch of the dispatcher now reads the parameters before answering "Recovery requires a local agent", which was the old order.

## DEV-17: Contract additions of the capabilities report, a raised allowance and a dev-dependency
- Ref: design D2, D4, D15; tasks.md 3.4
- Planned: `b.report(|parts, rt| …)` exists (D4); the allowance is only lowered except where a task adds kernel code on purpose; the report types move to `querymt-agent-protocol-types`.
- Implemented: (1) `AgentRuntimeBuilder::report`, `ReportParts` and `LocalAgentHandle::extension_report` are added to `extension/` (the D4 sketch had no signature), and `AgentRuntimeBuilder::notification_when::<N>(pred)`, which D4 does not name: D4 asks the profiles extension to register "their notification with the predicate", and a notification had no predicate. (2) The allowance is raised from 43388 to 43467 production lines and `mesh` from 384 to 391 (the report types' contribution API, the notification registrations and the extension report closures live in kernel-list files); `schedul` is lowered from 147 to 119 and `recipe` from 52 to 51 by 3.2. The public-item list gains `ReportParts` with its five fields, `AgentRuntimeBuilder::{notification_when, report}`, `LocalAgentHandle::extension_report`, and `LocalAgentHandle::{model_inventory, oauth_service, schedules}` (DEV-14) and loses `clear_scheduler_handle`, `scheduler`, `start_scheduler` (1414 items). (3) `crates/agent` gets `querymt-agent-protocol-types` (a workspace path package, no external dependency) as a dev-dependency, because its handle tests read the report types that left the runtime.
- Why: (1) the contract had to carry the flags and the conditional notifications the report lists; (2) D15 permits kernel code added on purpose; (3) the types have moved.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: `b.report(|parts, rt| …)` is D4's contribution (`parts` holds the flags, the transport description and the optional fields, not the lists), and `notification_when` is what D4's profile notification "with the predicate" needs; design.md D2 ("Methods") now lists `notification_when`, `report`/`ReportParts` and `extension_report` among the differences of the code from the sketch. The raise is kernel code added on purpose by 3.2 to 3.4 (D15, the allowance comment's exception) and the kernel check passes at 43467 lines and 1414 items; the allowance comment now records it. A dev-dependency on the lower contract package is no feature edge (D1). Because the report is now built from the router, the review added the stop-gap `report_differs_from_the_baseline_only_as_accepted` until the golden test of 3.5 (tasks.md 3.4).


## DEV-18: Test-only handler counter in the router raises the allowance
- Ref: tasks.md 3.4 (`listed_method_is_served`); design D4 (golden test paragraph), D15
- Planned: `listed_method_is_served` "wraps every registered handler in a counter"; the allowance is only lowered except where a task adds kernel code on purpose.
- Implemented: no wrapper type; `extension/router.rs` `dispatch` counts a call per method name in a `#[cfg(test)]` field `Router::reached`, immediately before the handler future is created, and `LocalAgentHandle::extension_handler_calls` (`#[cfg(test)]`, `pub(crate)`) reads it. The count is therefore the number of times the router passed a parsed call to the handler, which is what "the handler was reached" means; invalid-params answered by the router does not count. The test code is in `control/capabilities_baseline_tests.rs`. The `#[cfg(test)]` items sit in kernel-list files before their `mod tests`, so they count as production lines: the allowance goes from 43467 to 43482 (no public item changes, 1414).
- Why: a wrapper around each registered handler would need a second generic layer over the `MethodHandler` bound; a counter at the single place every call passes is smaller and cannot miss a handler.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D4 asks that `listed_method_is_served` shows the handler of each listed method was reached, and that invalid-params from the router does not count; a count taken in `dispatch` after `parse` and before `invoke` is exactly that, and it covers every registered handler because every call passes there (the review checked that a missing fixture entry panics and that the assertion is `after == before + 1`). It contradicts no requirement or design decision; tasks.md 3.4 now names the counter. The 15 lines are `#[cfg(test)]` items that the line rule of D15 counts as production lines; the raise is recorded in the allowance comment under its exception, as for DEV-17.

## DEV-19: Mesh handlers are left out of a build without the mesh feature; two `cfg` lines raise the allowance
- Ref: tasks.md 3.6; design D15
- Planned: "stop registering the mesh and remote-session extensions in that build".
- Implemented: the registration is `#[cfg(feature = "remote")]` in `default_extensions`; so that the unregistered code is not dead code, the `Mesh` and `RemoteSessions` extension values with their method and notification types are in an inline `#[cfg(feature = "remote")] mod mesh_ext` in `agent/handle/ext_methods.rs`, and the modules `ext_mesh` and `ext_remote` (the `handle_ext_mesh_*` and `handle_ext_remote_*` handlers) are `#[cfg(feature = "remote")]` in `agent/handle/mod.rs`. `with_profiles_or_mesh` asks a local `mesh_running` (the old `has_mesh_access_store`, which was `mesh().is_some()`) until 3.9. The two attribute lines in `mod.rs` are kernel production lines, so the allowance goes from 43482 to 43484 (no public item changes).
- Why: without the gates a build without the mesh feature has unused handlers (`-D warnings`), and the 3.6 text asks that the extensions are not registered, not that the code is deleted; keeping the handlers compiled would also keep the mesh in a build that has none.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: 3.6 asks that the two extensions are not registered in a build without the mesh feature; leaving their handlers uncompiled there is the only way to do that under `-D warnings`, and it is what the spec asks ("Mesh method in a build without the mesh feature": `-32601`), which `mesh_method_in_a_build_without_the_mesh_feature` asserts for all 18 methods. The answers that change are listed under 3.6 and in the BREAKING entry of `CHANGELOG.md`. It contradicts no requirement or design decision; tasks.md 3.6 now says the handlers are compiled only with the mesh feature. Two lines of allowance are recorded in the allowance comment.

## DEV-20: Contract additions of task 3.9 and a raised allowance
- Ref: design D2, D4, D6, D9, D15; tasks.md 3.9
- Planned: `OriginId` and `TurnPrincipal::origin` (D6) and the "mesh is active, and when that changes" part of `EndpointResolver` (D9) are added in place; the allowance is only lowered except where a task adds kernel code on purpose.
- Implemented: `extension/turn_principal.rs` (`OriginId`, a newtype over the stored `ScheduleOrigin` compared by value, built with `OriginId::of`; `TurnPrincipal` with `origin()` and `check_mutation()`, an `async_trait`, `PeerTurn` implements it in `agent/session_actor.rs`) and `extension/endpoint_resolver.rs` (`EndpointResolver::{mesh_active, mesh_changes}`, `PortId::EndpointResolver`, `Ports::endpoint_resolver`, `PortsMut::endpoint_resolver`). The mesh extension (`Mesh`, now a struct holding `agent/remote/endpoints.rs` `MeshEndpoints` over the provider's mesh slot) provides the port. `SchedulerActor::new`/`spawn` take `Option<Arc<dyn EndpointResolver>>` (none in a build without the mesh: a peer schedule then fires as it did in that build before; with a resolver that reports no mesh it waits, as before). `TurnPrincipal::check_mutation` is the `PeerTurn::check_schedule_mutation` check (sessions allowed); D6 names the method `check_mutation()`. The allowance goes from 43484 to 43583 lines, `mesh` 391 to 393, `peer` 424 to 425, `schedul` 119 to 125; the public list gains the 12 items of the three additions (1426).
- Why: the types are what 3.9 asks for; `OriginId` wraps `ScheduleOrigin` (a type of the lower package that the stored schedule already carries) so that the two sides cannot spell the same requester differently.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D6 asks for `origin() -> OriginId`, a newtype compared by value, and names `check_mutation()`; D9/D14 ask for the part of `EndpointResolver` that says whether a mesh is active and when that changes, provided by the mesh. That is what landed. `OriginId::of(origin) != peer.origin()` gives the answer `owns_schedule` gave (`ScheduleOrigin::Peer` has only `host` and `peer`; a local origin is refused). The behaviour in each build is unchanged: with `remote` both `Schedules::start` and the node manager pass a resolver over the same `config.provider.mesh` slot (the default composition always registers `Mesh`), so a due peer schedule waits while no mesh is active as before; without `remote` there is no resolver and the deferral is skipped, as the old `cfg` did. The review fused the `mesh_changes` stream in the reconciliation loop (an ended `unfold` stream panics when polled again; the trait allows it to end). It contradicts no requirement or design decision; tasks.md 3.9 now names `OriginId` over `ScheduleOrigin` and the new argument of `SchedulerActor::spawn`. The 99 lines and 12 public items are contract code added on purpose by 3.9 and recorded in the allowance comment.
