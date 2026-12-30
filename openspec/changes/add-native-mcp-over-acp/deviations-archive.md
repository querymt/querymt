# Deviations archive

## DEV-36: Account for the attachment refusal reason
- Ref: Backend addition 4; `session-mcp-servers` delta, “Attachment refusal reports only tool policy”.
- Planned: Preserve the approved kernel production allowance of 51,138 lines.
- Implemented: The shared policy check at admission and recheck adds a fixed JSON reason only for tool configuration refusals. Raised the allowance to the measured 51,140 lines.
- Why: Isolate the refusal without changing other `-32002` responses or including private policy details.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
- RULING DEV-36: (Accept increase) Raise the kernel production allowance from 51,138 to 51,140. The shared refusal mapping is required at admission and recheck, correctly placed, and preserves unrelated errors, public items, test-support allowance and package boundaries.

## DEV-33: Account for unified native attachment admission
- Ref: `session-tool-inventory` delta; design section 4.
- Planned: Preserve the kernel allowance and keep independent providers outside the client attachment exemption.
- Implemented: As directed, share ordinary native admission and derive the exemption from live independent attachments as well as ordinary client names. Raise the production allowance from 51,071 to the measured 51,089; no public contracts or dependency edges changed.
- Why: Catalog admission, inventory and execution must agree without giving a detached provider continuing access.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
- RULING DEV-33: (accept) The 18-line increase implements required shared admission for live attachments while preserving strict policy and base overrides. No compensating reduction is warranted.
- AMEND tasks.md DEV-33: Raise the measured kernel production-line allowance from 51,071 to 51,089 for unified native attachment admission and live independent attachment exemptions. Preserve the public-item snapshot, test-support allowance and package boundaries.

## DEV-34: Account for native per-call approval
- Ref: `mcp-tool-invocation` delta; design sections 4 and 5.
- Planned: Use ordinary approvals without a native catalog marker or capability flag and preserve the kernel allowance.
- Implemented: As directed, advertise and enforce an opt-in native catalog requirement, and invalidate grants when it changes. Raise the production allowance from 51,089 to the measured 51,115 after lint cleanup; no existing public Rust contract or dependency edge changed.
- Why: A provider can demand a fresh user decision without granting itself permission or forwarding private metadata.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
- RULING DEV-34: (accept) The 26-line post-lint increase implements required native per-call approval enforcement and grant invalidation without weakening existing approval policy.
- AMEND tasks.md DEV-34: Raise the measured kernel production-line allowance from 51,089 to 51,115 after lint cleanup for native per-call approval enforcement and grant invalidation. Preserve the public-item snapshot, test-support allowance and package boundaries.

## DEV-35: Account for native tool failure diagnostics
- Ref: `mcp-tool-invocation` delta, native outcome reporting; design section 4.
- Planned: Keep untrusted wire errors private and preserve the kernel allowance.
- Implemented: As directed, distinguish timeout and overload in user and model output and report only a bounded, escaped provider label, message and code for an inner MCP error. Raise the production allowance from 51,115 to the measured 51,138; no public contracts or dependency edges changed.
- Why: Expose actionable diagnostics without forwarding private error data, carrier metadata or request state.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
- RULING DEV-35: (accept) The 23-line increase implements the requested failure distinctions and bounded, escaped diagnostics without exposing private error data. No compensating reduction is warranted.
- AMEND tasks.md DEV-35: Raise the measured kernel production-line allowance from 51,115 to 51,138 for native timeout, overload and bounded inner-error diagnostics. Preserve the public-item snapshot, test-support allowance and package boundaries.

## DEV-32: Keep unanswered SDK cancellation local to its operation

- Ref: `design.md`, decision 5; tasks 2.3 and 2.4.
- Planned: Do not wait indefinitely for remote acknowledgment. The first implementation revoked the connection after 2 seconds without SDK settlement.
- Implemented: Deliver the terminal outcome immediately. Bound local stdio cancellation writes or queued withdrawal to 2 seconds. Retain the SDK waiter and slot until reply or teardown, discarding late outcomes including registration-unavailable errors. JSON drivers remove pending entries locally.
- Why: Releasing slots before SDK settlement would allow unbounded pending entries.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter — “(Accept bounded SDK waiter retention) Retain each operation’s slot until late reply or connection teardown, independently of immediate terminal delivery. This preserves cancellation isolation, bounds SDK state, and returns `Overloaded` at saturation without disconnecting a healthy connection, consistent with the existing spec and design.”

## DEV-31: Notify idle sessions on ordinary native route loss

- Ref: `session-tool-inventory / Revoke native tools promptly and privately`, tasks 3.5 and 6.4.
- Planned: Notify affected clients on registration loss and disconnect within the 51,061-line kernel allowance.
- Implemented: A shared generation-checked watcher removes revoked catalogs and emits `ToolsChanged` for cold setup, replacement and independent attachment. The allowance matches the measured 51,071 production lines (+10).
- Why: An idle session sharing a released registration lost its tools silently. The regression test failed before and passed after the fix. Route identity and inventory mutation belong in the kernel.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "RULING DEV-31: (Accept measured increase) Raise the kernel allowance from 51,061 to 51,071 production lines. The shared generation-checked watcher at `crates/agent-kernel/src/agent/core.rs:651` fulfills required revocation notifications across all three publication paths without dead or misplaced code."

## DEV-30: Use devShell equivalents for selected Linux CI
- Ref: task 7.3; `.github/workflows/test-python-packages.yml:65`; `.github/workflows/test-gpui.yml:254`
- Planned: Mirror the selected Linux CI jobs, including the Python Rust suite and dashboard browser smoke.
- Implemented: Used nextest for the Python Rust tests, Nix maturin with a scratch CPython 3.11 virtualenv, and Nix headless Chromium on a free loopback port for the dashboard. The matching-encoding probe satisfied the workflow's 304 assertion; the probe without gzip was diagnostic only.
- Why: Honor test isolation, the nextest-only suite requirement, and the prohibition on global installs and fixed live ports. No product, workflow or test assertion changed.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-29: Combine stock ownership scenarios and stage the remaining checks
- Ref: tasks 4.1 and 6.1-6.4; verification convention
- Planned: Verify each scenario with production-path red/green evidence per behavior task.
- Implemented: A post-attach subscription broke the shared ownership assertion; restoring production behavior passed. Session-specific disables are absent (search evidence in tasks.md); `turn-session-tools-off` owns them.
- Why: Keeping one controller across resume and provider attachment tests continuity. A remote bookmark cannot prove loaded-mesh isolation.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "RULING DEV-29: (accept combined fixture) The shared two-client fixture exercises all three named scenarios on both JSON transports while preserving controller continuity. Retain production-path red/green evidence per behavior task, mandatory loaded-mesh isolation with a forwarding spy, positive discovery on all three supported transports and passing group 6 nextest gates; session-specific disables are inapplicable only upon reviewer confirmation of their absence."

## DEV-27: Measure the kernel allowance for independent provider references
- Ref: tasks 6.1-6.2; design sections 2-4
- Planned: Add connection-scoped, idle-only mutations without changing existing Rust contracts.
- Implemented: Add `#[doc(hidden)]` methods `AgentRuntime::attach_native_mcp_provider` and `AgentRuntime::detach_native_mcp_provider` and raise the production allowance from 50,808 to 51,061 lines. No existing public item changes.
- Why: The provider set belongs beside `effective_servers` in the kernel. ACP needs scoped entry points without a kernel-to-ACP dependency.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer. RULING DEV-27: (accept hidden methods and measured allowance) The reviewer's superseding decision resolves the escalation. Retain both hidden `AgentRuntime` entry points and the 51,061-line allowance; ACP calls both methods and the kernel owns the required lifecycle logic.

## DEV-28: Stage independent-provider verification before advertisement
- Ref: tasks 4.1 and 6.1-6.4; tasks.md verification convention
- Planned: Verify all named scenarios, advertise the pair per connection and run group 6 boundary suites.
- Implemented: Wired the pair and verified draft-only stdio, unknown and uninitialized embedded targets, kernel idle gating, handle ownership and reuse, and provider admission without the ordinary exemption. Review reran the existing focused cases under nextest. No independent-provider capability listing is enabled. Keep the tasks unchecked.
- Why: The context stop marker arrived before the remaining fixtures. Endpoint guards, unloaded/remote/stale targets, queued prompts and concurrent mutations, applicable session-disable rules, stock two-client ownership, revocation and group 6 suites still need verification. These checks are mandatory before pair advertisement.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "RULING DEV-28: (staged verification) Accept the partial implementation with tasks 4.1 and 6.1–6.4 unchecked and the pair unadvertised. Require all remaining scenarios and group 6 boundary suites to pass under nextest before advertisement, without waiving any checks."

## DEV-26: Stage shared duplex coverage behind the group 5 boundary
- Ref: task 5.3; group 5 verification boundary
- Planned: Verify duplex behavior and the facade suite before merging v1 advertisement and documentation.
- Implemented: Verified SDK stdio and both JSON paths. On tree `6a29f13965bb08aaeb6e1135d24ec721549ff89d`, `cargo t-agent --locked --no-fail-fast` under nextest passed (856 passed, 5 skipped), including `loaded_session_emits_live_delegation_completion_without_reloading`.
- Why: The maintainer superseded the isolated libtest exception. No baseline comparison or exception was needed under nextest.
- Decision: maintainer
- Status: resolved
- Decided by: maintainer. Reviewer supersedes DEV-26: run full cargo t-agent --locked --no-fail-fast with nextest on current work. If green record and close DEV-26.

## DEV-25: Stage the cross-transport wire fixture
- Ref: `tasks.md`, 5.3
- Planned: Verify one scripted peer across all three duplex transports, including coexistence, before projecting the v1 flag and publishing examples.
- Implemented: Verified ordinary setup and invocation on both JSON edges first. The stdio test still uses its separate fixture. Additional cancellation, progress, error, coexistence, documentation and group-boundary checks remain required. No flags changed; 5.3 remains unchecked.
- Why: The context stop marker arrived during the focused fixture work.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-24: Use libtest for focused JSON duplex verification
- Ref: `tasks.md`, 5.2 verification convention
- Planned: Run the named transport tests and compatibility fixture with `cargo nextest`.
- Implemented: Ran the equivalent nonempty `cargo test` filters serially in the project devShell, including the downstream compatibility fixture. The suite, advertisement and integration gates are unchanged.
- Why: `cargo nextest --version` reported `no such command: nextest` in the devShell.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-23: Stage JSON duplex verification
- Ref: task 5.2; design decisions 1 and 5
- Planned: Verify both JSON drivers through close, drop, stalled writers and concurrent permission traffic, including withdrawal before physical write and reserved control delivery.
- Implemented: Shared dispatch commits after response enqueue and releases replay holds after admission. Both drivers reuse reply correlation and ID allocation, reserve cancellation capacity and exercise explicit close during discovery. WebSocket pre-write withdrawal, control priority, saturation, implicit drop and concurrent permission coverage remain outstanding.
- Why: Staged at the context budget without changing completion gates.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
- RULING DEV-23: (Accept staged verification) Both JSON fixtures exercise pending discovery during explicit close, but reserved cancellation capacity does not establish writer priority or pre-write withdrawal. Keep 5.2 unchecked and both capabilities unadvertised until all outstanding implementation and verification requirements pass.

## DEV-22: Add a scoped setup guard to the kernel boundary
- Ref: task 5.1; design decision 1
- Planned: Roll back provisional native routes unless the connection queues a successful setup response.
- Implemented: Add `NativeMcpSetup`, `NativeMcpScope::begin_setup` and `NativeMcpSetup::commit` to the boundary snapshot; raise the production allowance from 50,753 to 50,808 lines. Existing scoped callers retain their immediate-activation behavior. Use serial libtest in place of nextest, which is not installed in the devShell.
- Why: The edge must confirm response ordering, while the kernel must keep uncommitted routes out of tool selection. The additive guard avoids changing existing dispatch and peer snapshot contracts.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
- RULING DEV-22: (Accept) The additive setup guard enforces provisional-route rollback and response ordering without changing baseline public contracts. Accept the measured kernel allowance increase from 50,753 to 50,808 and serial libtest substitution for the same focused tests, preserving all completion gates.

## DEV-21: Stage stdio setup verification before the duplex group
- Ref: task 5.1; design decision 1, setup response commitment
- Planned: Verify actual duplex setup, held live delivery and rollback of provisional routes on setup failure.
- Implemented: SDK duplex tests now verify held live delivery after the response, replay before it and rollback after replay overflow. The setup guard prevents provisional tool selection. Both capabilities remain unadvertised.
- Why: Staged verification stopped at the context budget; the follow-up completed the missing checks.
- Decision: arbiter
- Status: resolved
- Decided by: arbiter
- RULING DEV-21: (Accept staged verification) Keep 5.1 unchecked and both capabilities unadvertised until held-live delivery is verified on the duplex fixture and provisional-route rollback is implemented and verified on setup failure. The writer orders attribution correctly but does not roll back kernel routes; staging preserves design decision 1 without weakening any test or completion gate.

## DEV-20: Verify preserved behavior with temporary faults
- Ref: tasks 4.6 and 4.7, verification convention
- Planned: Demonstrate a failing production-path THEN before passing each behavior fixture.
- Implemented: Temporarily misclassified peer input as failed and traced unredacted native results. Both interaction fixtures failed on peer status and the diagnostics fixture detected opaque state in traces. All three passed after removing both faults.
- Why: Existing behavior already satisfied the assertions. Fault injection demonstrated sensitivity without changing tests or retaining production changes.
- Decision: reviewer
- Status: resolved
- Decided by: reviewer

## DEV-17: Account for bound native approvals
- Ref: tasks.md 4.2; design decision 4
- Planned: Recheck the bound native route, definition and policy after hooks and approval, without changing peer grants.
- Implemented: Raise the measured kernel production-line allowance from 50,660 to 50,711 for actor-local weak grant identities, offline argument validation and dispatch checks. The public-item snapshot and test-support allowance are unchanged.
- Why: The checks and native grant storage belong at the existing kernel execution boundary.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. “(Accept) Approve the measured kernel allowance increase from 50,660 to 50,711 production lines. Actor-local grant identities, offline argument validation and dispatch revalidation implement design decision 4 at the correct execution boundary.”

## DEV-19: Account for native cancellation ordering
- Ref: task 4.4; `scripts/agent-kernel-allowance.json`
- Planned: Preserve the kernel boundary while giving the native transport one terminal winner.
- Implemented: Raise the measured kernel allowance from 50,735 to 50,753 production lines. Public items, test-support allowance, and package edges are unchanged.
- Why: Both the native operation and the prepared-call scheduler previously raced the run token; both must let a ready native outcome win without changing peer scheduling or starting a cancelled native operation.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. “(Accept) Raise the measured kernel allowance from 50,735 to 50,753 production lines. All 18 lines support required native cancellation ordering, preserving a completed outcome and preventing cancelled dispatch without changing peer scheduling.”

## DEV-18: Account for the native progress relay
- Ref: tasks.md 4.3; design decisions 4 and 5
- Planned: Reuse the normal transient, throttled MCP progress sink for native calls.
- Implemented: Raise the measured kernel production-line allowance from 50,711 to 50,735 for the native request-scoped progress relay and shared sink construction. The public-item snapshot and test-support allowance are unchanged.
- Why: Route watch updates into the existing execution path without spawning a separate relay task.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. “(Accept) Approve the measured kernel allowance increase from 50,711 to 50,735 production lines. The request-scoped progress relay and shared transient throttled sink implement design decisions 4 and 5 without a separate relay task.”

## DEV-15: Account for the public fork preparation guard
- Ref: task 3.7; `scripts/agent-kernel-allowance.json`
- Planned: Reject explicit native declarations on unmaterialized forks before allocating work.
- Implemented: Also reject at the public `SessionMaterializer::prepare_fork_session` entry point and raise the measured kernel production-line allowance from 50,649 to 50,650. Public signatures and package boundaries are unchanged.
- Why: Direct Rust callers could bypass the `SendAgent` guard and silently create a fork without its requested native server.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. “Accept 50,649 to 50,650 kernel lines. The direct fork guard at `crates/agent-kernel/src/agent/session_materializer.rs:1076` closes a real bypass before session work, as required by the specification.”

## DEV-16: Verify ordinary native admission before independent providers
- Ref: task 4.1; design section 4; `scripts/agent-kernel-allowance.json`
- Planned: Verify inventory and execution for ordinary and independent native tools, including applicable session disables.
- Implemented: Share one ordered peer/native view per inventory or model read. Verify ordinary strict admission, base overrides, deny, collisions and disconnect. Defer independent admission until group 6 and session-disable checks until applicable.
- Why: The stock provider pair is not wired. The former inventory merged tool definitions but counted and classified servers from the peer-only snapshot.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. “Accept 50,650 to 50,660 kernel lines for the design-required shared ordered inventory view at `crates/agent-kernel/src/agent/session_tool_inventory.rs:31`. Keep task 4.1 unchecked until independent-provider admission and applicable session-disable requirements are verified, without weakening any acceptance criteria.”

## DEV-13: Account for native registration and actor lifetimes
- Ref: tasks 3.3, 3.5–3.7, 7.2; design decisions 1–2
- Planned: Revoke per-registration and per-actor work without widening the existing peer APIs or feature boundaries.
- Implemented: Raised the measured kernel line allowance from 50,496 to 50,649. The API snapshot adds only the defaulted `NativeMcpPort::registration_lifetime` method; no existing implementation needs to define it. The ACP driver owns the parent token and exposes only a child cancellation signal. No dependency or test-support allowance changed.
- Why: Catalog synchronization, atomic mixed replacement and actor teardown belong in the kernel; it cannot reach into the ACP registration registry.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. “Accept the measured 50,649-line kernel allowance and defaulted `NativeMcpPort::registration_lifetime` method. The additional code implements required registration and actor revocation, and the additive method preserves existing implementations and kernel-to-ACP dependency boundaries.”

## DEV-14: Actor revocation verified ahead of cross-package setup boundaries
- Ref: task 3.7
- Planned: Verify actor revocation together with mesh remote/restored and fork/delegation scenarios.
- Implemented: Verified actor-stop revocation with a retained runtime and reopening without declarations, and documented the setup boundary. The named mesh and delegation scenarios are still pending; task 3.7 remains unticked.
- Why: The round reached the context stop marker during 3.7.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer. Only the order of verification changed.

## DEV-1: Split the no-return-route guard from the scoped port
- Ref: `tasks.md`, 1.4
- Planned: Add the scoped kernel port and dispatch route together with rejection on paths without return routing.
- Implemented: Added only the shared request-only rejection and the line-oriented stdio regression. Left 1.4 unticked and native support unadvertised; no scoped API or admission path was added.
- Why: The round reached its context stop marker during 1.4. The verified guard is safe on its own and leaves the existing public contracts unchanged.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-2: Account for the scoped kernel port in the line budget
- Ref: `tasks.md`, 1.4 and 7.2; `scripts/agent-kernel-allowance.json`
- Planned: Add a kernel-owned outbound operation port and scoped entry points while preserving existing public signatures and package boundaries.
- Implemented: Listed the new port file in the kernel gate and raised the production-line allowance from 49,655 to the measured 49,812. The public API snapshot records only additive items.
- Why: The prior allowance was fully used. The port and entry points belong in the kernel; hiding them from the gate or removing unrelated code would not preserve the design.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
  > (Accept measured increase) Raise the kernel allowance from 49,655 to 49,812 production lines. The 157-line increase covers the design-required scoped port and additive entry points, preserves existing signatures and package boundaries, and satisfies the gate’s documented deviation policy.

## DEV-3: Driver accounting verified before transport budgets
- Ref: `tasks.md`, 2.3; `design.md`, section 5
- Planned: Bound registration history, active work, bytes and queues through release, with control capacity reserved.
- Implemented: Verified per-connection operation slots, native JSON payload limits, and retained capacity through delayed cancellation settlement and unread outcomes. Raw frame, decoded media, registration, and general transport queue budgets and control reserve are not implemented. Task 2.3 remains unticked and native advertisement remains off.
- Why: The pinned SDK byte-stream adapter parses unbounded lines and its actors use unbounded queues before the operation driver sees a frame. A driver payload check cannot substitute for bounding those transport resources.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-4: Worker cancellation precedes physical writer integration
- Ref: `tasks.md`, 2.4; `design.md`, section 5
- Planned: Suppress unsent work and reap worker and transport state under deadlines.
- Implemented: The driver resolves cancellation, deadlines and EOF locally, tracks workers through settlement, and revokes admission if the link does not settle. The SDK publishes into a queue and arms cancellation at publication; the fixture proves cancellation before publication, not between enqueue and the first byte. Production transport shutdown wiring and deadline-specific fixtures remain open. Task 2.4 remains unticked.
- Why: The SDK prepared-request handle does not let the driver withdraw an already queued frame or close the physical edge. That needs a writer boundary and connection-owned teardown before advertisement.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-5: Physical stdio limits before full connection admission
- Ref: `tasks.md`, 2.3; `design.md`, section 5
- Planned: Bound registration history, decoded media, and every connection queue through release, with reserved control capacity.
- Implemented: Bounded raw lines, the input handoff and serialized output lanes on the SDK stdio duplex path. Reserved control slots and verified they can make progress ahead of queued native frames. Task 2.3 remains unticked and native advertisement stays off.
- Why: The SDK exposes its transport channel but not bounded admission to its internal outgoing, task or parked-message queues. Those producers and handlers need admission limits before stock activation. Registration admission and decoded media have no wired call sites yet.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-6: Verify mixed setup validation before making native catalogs available
- Ref: `tasks.md`, 3.1
- Planned: Validate and materialize native declarations in new, cold load and cold resume in one task, with both setup scenarios verified.
- Implemented: Verified request-shape rejection on the scoped runtime for mixed duplicate names, empty native IDs and duplicate native IDs. These requests neither create a session nor call the port. Well-formed native setup still fails closed, and 3.1 remains unticked. Connection history, workspace and tool policy still need to be checked in the setup flow before catalog effects.
- Why: This round established the transport budgets and verified the atomic shape check; native materialization and the ready-server scenario need the next round.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-7: Account for mixed-list validation in the kernel allowance
- Ref: `tasks.md`, 3.1; `scripts/agent-kernel-allowance.json`
- Planned: Validate native setup under the kernel's existing mixed-list validation without changing public contracts or package boundaries.
- Implemented: Raised the production-line allowance from 49,812 to the measured 49,832. The public-item list and test-support allowance are unchanged.
- Why: The original allowance was fully used. The extra lines validate request shape at the existing scoped entry point and share the duplicate-name check with the peer path.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "(accept increase) Accept the measured kernel allowance increase from 49,812 to 49,832 production lines. The 20 lines implement scoped native validation and shared duplicate-name checks without expanding public contracts or dependency boundaries."

## DEV-8: Account for native cold setup and catalog validation
- Ref: tasks 3.1–3.2; design decisions 1, 2 and 4
- Planned: Integrate authorized setup without changing existing Rust entry points or public peer snapshot types.
- Implemented: Raise the kernel allowance from 49,832 to 50,198 production lines and list both defaulted registration methods in the public API snapshot. The test-support allowance is unchanged.
- Why: This change introduces `NativeMcpPort`; the public-item list removes or alters no entry from `08c3ac100`. The kernel-owned port supports validation before effects while the ACP driver owns and atomically rechecks registration history.
- Decision: maintainer
- Status: accepted
- Decided by: reviewer. option 1, accept the addition. Keep the defaulted `check_registrations` and `admit_registrations` on `NativeMcpPort` and raise the kernel allowance to the measured 50,198 production lines.

## DEV-9: Verify catalog materialization before invocation
- Ref: task 3.2; mcp-server-connection / Paginated tools become available together
- Planned: Verify both pages appear together and the advertised tool can be invoked without extra discovery.
- Implemented: Verify the complete, private actor catalog, the no-tools capability path, and isolated catalog skips with a controlled port. Leave the task unchecked: the normal offered-tool dispatch path does not yet invoke that catalog, and profile-routed cold load does not yet include catalog skips in response metadata.
- Why: This round stops at the context limit. The bounded native catalog is not exposed as MCP peer adapters or advertised on stock connections.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "(Accept staged verification) Keep task 3.2 unchecked. The controlled tests establish catalog materialization, not normal invocation, and profile-routed cold load still lacks skip metadata; retaining both requirements permits staging without weakening the specification."

## DEV-10: Native catalog bindings and refresh exceed the kernel allowance
- Ref: tasks 3.2–3.3, 7.2; `scripts/agent-kernel-allowance.json`
- Planned: Bind and refresh native tools privately without changing public peer contracts or dependency edges.
- Implemented: Raised only `production_lines` to the measured 50,496 across 147 files. The API snapshot, test-support allowance and package boundaries are unchanged.
- Why: Review traced the added code to session-owned catalog lifetimes, refresh, policy invalidation, ordered offers, dispatch and profile skip reporting.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "(measured increase) Raise only `production_lines` in `scripts/agent-kernel-allowance.json:3` from 50,198 to 50,496. The 298 additional lines implement design-required kernel responsibilities, and review confirmed no dead or misplaced code."

## DEV-11: Verify freshness and invalidation before unsolicited notifications
- Ref: task 3.3; `mcp-server-connection / Unsolicited refresh is ignored`
- Planned: Verify isolated TTL reuse, generation-checked refresh and unsolicited notification rejection together.
- Implemented: Model and explicit inventory reads refresh stale native catalogs from the beginning. A controlled model fixture proves private-page isolation, malformed hints, expiry, and that policy invalidation after a refresh starts prevents publication. A concurrent read does not wait behind an already in-flight refresh. The wire-notification fixture and explicit same-actor replacement-generation fixture remain unverified; 3.3 stays unticked.
- Why: This round reached the context stop marker during 3.3; the controlled kernel port does not receive unsolicited wire notifications.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-12: Fail closed on remembered native tool approvals until identity-scoped grants
- Ref: tasks 3.2, 4.2; design decision 4
- Planned: Run normal offered-tool dispatch and remember native permissions for the exact actor and provider generation.
- Implemented: Native session-scoped approval requires a fresh decision for each call without reading or writing peer session grants. Dispatch rechecks the offered binding before invocation.
- Why: Name-based grants must not authorize same-name replacements. Identity-scoped grants and approval-race tests remain under 4.2.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "(retain temporary fail-closed behavior) Keep fresh per-call approval for native tools requiring session approval until task 4.2 implements identity-scoped grants. `crates/agent-kernel/src/agent/execution/tool_calls.rs:1153` prevents reuse of name-scoped peer grants without weakening the final design requirement."
