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
